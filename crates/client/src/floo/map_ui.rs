//! The map screen (docs/design/floo-map.md): `M` opens a full-screen panel built from HL's own
//! map/Floo icon textures (`UI_T_PlayerMarker`, `UI_T_Map_FastTravelFireplace_Grey`,
//! `UI_T_FastTravelSealFront`) and the HL UI theme (`crate::ui_theme`) — a world tab bar, a list
//! of that world's Floo points (discovered ones have a Travel button; undiscovered ones are
//! greyed with the locked fireplace icon), and a top-down canvas plotting every point plus the
//! player (and other players) by position, pannable/zoomable.
//!
//! The canvas is a schematic plot of real region data (point positions, to scale, grouped by
//! `WorldName`) rather than HL's in-engine camera-rendered map texture (`UI_BP_MapCamera` /
//! `UI_BP_Map_OverlandHogwarts`'s silhouette mesh) — see docs/design/floo-map.md "Scope" for why
//! and what a later pass would add.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use bevy::{
    input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit},
    prelude::*,
};
use hlassets::provider::Provider;

use super::{data::FlooPoint, discovery::Discovery, travel::FlooTravelRequest, FlooPoints};
use crate::{
    camera::{InputBlocked, LocalPlayer},
    net::avatar::RemoteAvatar,
    ui_theme::{self, FontRole, UiTheme},
};

/// Open/closed and which world's points are listed/plotted.
#[derive(Resource, Default)]
pub struct MapState {
    pub open: bool,
    pub world: String,
    zoom: f32,
    pan: Vec2,
    dragging: bool,
}

impl MapState {
    fn zoom_or_default(&self) -> f32 {
        if self.zoom <= 0.0 { 1.0 } else { self.zoom }
    }
}

/// HL's map icon textures (loaded once; `None` fields mean the install couldn't be read — the
/// screen still works with plain coloured squares, same fallback posture as `ui_theme`).
#[derive(Resource, Default)]
pub struct FlooIcons {
    pub player: Option<Handle<Image>>,
    pub other: Option<Handle<Image>>,
    pub undiscovered: Option<Handle<Image>>,
    pub discovered: Option<Handle<Image>>,
}

pub fn load_icons(mut commands: Commands, mut images: ResMut<Assets<Image>>) {
    let icons = match crate::world::direct::shared_provider() {
        Ok(p) => load_icons_from(&p, &mut images),
        Err(e) => {
            warn!("floo: map icons unavailable ({e:#})");
            FlooIcons::default()
        }
    };
    commands.insert_resource(icons);
}

fn load_icons_from(p: &Provider, images: &mut Assets<Image>) -> FlooIcons {
    let mut one = |path: &str| -> Option<Handle<Image>> {
        match ui_theme::load_tex(p, path, 128) {
            Ok(t) => Some(images.add(t.into_image())),
            Err(e) => {
                warn!("floo: {path}: {e:#}");
                None
            }
        }
    };
    FlooIcons {
        player: one("/Game/UI/Icons/Map/UI_T_PlayerMarker"),
        other: one("/Game/UI/Icons/Map/UI_T_PlayerLocation"),
        undiscovered: one("/Game/UI/Icons/Map/UI_T_Map_FastTravelFireplace_Grey"),
        discovered: one("/Game/UI/Icons/Map/UI_T_FastTravelSealFront"),
    }
}

// ---------------------------------------------------------------------------
// Root layout (built once, content rebuilt on open / discovery / tab change)
// ---------------------------------------------------------------------------

#[derive(Component)]
pub(super) struct MapRoot;
#[derive(Component)]
pub(super) struct TabBar;
#[derive(Component)]
pub(super) struct ListPanel;
#[derive(Component)]
pub(super) struct Canvas;
#[derive(Component)]
pub(super) struct PlayerMark;
#[derive(Component)]
pub(super) struct OtherMark;
#[derive(Component)]
pub(super) struct PointMark(Vec3);
#[derive(Component)]
pub(super) struct PowderLabel;

#[derive(Component, Clone, PartialEq)]
pub(super) enum MapAct {
    Close,
    SelectWorld(String),
    Travel(String),
}

pub fn build_root(mut commands: Commands) {
    commands.spawn((
        MapRoot,
        Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), display: Display::None, flex_direction: FlexDirection::Column, padding: UiRect::all(px(24)), ..default() },
        BackgroundColor(Color::BLACK.with_alpha(0.88)),
        GlobalZIndex(500),
    ));
}

/// `M` toggles the screen (blocked while typing isn't a concern here: no text fields); closed
/// screens don't eat input, so the usual on-foot controls and the HUD keep working underneath.
pub(super) fn toggle(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<MapState>,
    mut root: Query<&mut Node, With<MapRoot>>,
    mut blocked: ResMut<InputBlocked>,
) {
    if keys.just_pressed(crate::bindings::key(crate::bindings::Act::Map)) {
        state.open = !state.open;
    } else if state.open && keys.just_pressed(KeyCode::Escape) {
        state.open = false;
    } else {
        return;
    }
    // HL's own map screen (`crate::hlui::map`) draws itself from `MapState`; this one only
    // shows with `OPENHL_HLUI=0`.
    if let Ok(mut node) = root.single_mut() {
        node.display = if state.open && !crate::hlui::enabled() { Display::Flex } else { Display::None };
    }
    blocked.0 = state.open;
}

#[allow(clippy::too_many_arguments)]
pub(super) fn clicks(
    buttons: Query<(&Interaction, &MapAct), Changed<Interaction>>,
    mut state: ResMut<MapState>,
    points: Res<FlooPoints>,
    discovery: Res<Discovery>,
    inv: Option<Res<crate::inventory::PlayerInventory>>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    mut travel: MessageWriter<FlooTravelRequest>,
    mut feedback: ResMut<BlockedFeedback>,
) {
    for (interaction, act) in &buttons {
        if *interaction != Interaction::Pressed {
            continue;
        }
        match act {
            MapAct::Close => state.open = false,
            MapAct::SelectWorld(w) => state.world = w.clone(),
            MapAct::Travel(name) => {
                // Owner's ask: "Travel disabled with a clear reason" (departure range, then Floo
                // Powder) — checked client-side first so a blocked trip never round-trips; the
                // server (`server::floo::receive_requests`) re-checks everything regardless.
                let blocked = points.0.iter().find(|p| &p.name == name).and_then(|point| {
                    let feet = local.single().ok()?.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT;
                    super::travel_reason(feet, &points, &discovery.points, super::powder_count(inv.as_deref()), point)
                });
                match blocked {
                    Some(why) => feedback.0 = Some((why, 4.0)),
                    None => {
                        travel.write(FlooTravelRequest(name.clone()));
                        state.open = false;
                    }
                }
            }
        }
    }
}

/// A blocked-travel reason shown under the list for a few seconds (the hand-built screen has no
/// per-row disabled state yet — `OPENHL_HLUI=0` fallback only; the default HL screen's tooltip
/// shows this live instead, see `hlui::map::update_gating`).
#[derive(Resource, Default)]
pub struct BlockedFeedback(pub Option<(String, f32)>);

/// Rebuilds the tab bar, list and static canvas markers whenever the screen (re)opens, the
/// world tab changes, or a new point was discovered — everything else (the player/other-player
/// markers, pan/zoom) updates every frame in [`update_canvas`].
pub(super) fn rebuild(
    mut commands: Commands,
    state: Res<MapState>,
    mut last: Local<(bool, String, usize)>,
    points: Res<FlooPoints>,
    discovery: Res<Discovery>,
    theme: Res<UiTheme>,
    icons: Res<FlooIcons>,
    root: Query<Entity, With<MapRoot>>,
    old: Query<Entity, Or<(With<TabBar>, With<ListPanel>, With<Canvas>)>>,
) {
    let key = (state.open, state.world.clone(), discovery.points.len());
    if !state.open || key == *last || !theme.settled() || crate::hlui::enabled() {
        return;
    }
    *last = key;
    let Ok(root) = root.single() else { return };
    for e in &old {
        commands.entity(e).despawn();
    }
    if points.0.is_empty() {
        commands.spawn((theme.text("No Floo points found for this world yet.", 18.0, theme.dim, FontRole::BodyItalic), ChildOf(root)));
        return;
    }
    let mut worlds: Vec<&str> = points.0.iter().map(|p| p.world_name.as_str()).collect();
    worlds.sort_unstable();
    worlds.dedup();
    let current = if worlds.contains(&state.world.as_str()) { state.world.clone() } else { worlds[0].to_owned() };

    // Header: title + close + tabs.
    let header = commands.spawn((TabBar, Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10), margin: UiRect::bottom(px(12)), ..default() }, ChildOf(root))).id();
    commands.spawn((theme.text("Floo & Map (M)", 26.0, theme.gold, FontRole::Header), ChildOf(header)));
    for w in &worlds {
        ui_theme::spawn_button(&mut commands, header, &theme, w, MapAct::SelectWorld((*w).to_owned()), *w == current, 14.0);
    }
    ui_theme::spawn_button(&mut commands, header, &theme, "Close (Esc)", MapAct::Close, false, 14.0);
    // Owner's ask: "the powder count shows on the map" — live-updated every frame (`update_header`),
    // not gated by `rebuild`'s own change-detection `key`.
    commands.spawn((PowderLabel, theme.text("", 14.0, theme.dim, FontRole::Body), Node { margin: UiRect::left(px(16)), flex_grow: 1.0, ..default() }, ChildOf(header)));

    // Body: list on the left, canvas on the right.
    let body = commands.spawn((Node { flex_direction: FlexDirection::Row, flex_grow: 1.0, column_gap: px(16), ..default() }, ChildOf(root))).id();
    let list = ui_theme::spawn_panel(&mut commands, body, &theme, Node { width: px(360), flex_direction: FlexDirection::Column, padding: UiRect::all(px(14)), row_gap: px(6), overflow: Overflow::scroll_y(), ..default() });
    commands.entity(list).insert(ListPanel);
    let mut rows: Vec<&FlooPoint> = points.0.iter().filter(|p| p.world_name == current).collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    for p in rows {
        let found = discovery.is_discovered(&p.name);
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8), ..default() }, ChildOf(list))).id();
        let icon = if found { icons.discovered.clone() } else { icons.undiscovered.clone() };
        if let Some(icon) = icon {
            commands.spawn((ImageNode { color: if found { Color::WHITE } else { Color::srgb(0.5, 0.5, 0.5) }, ..ImageNode::new(icon) }, Node { width: px(20), height: px(20), ..default() }, ChildOf(row)));
        }
        let label = display_name(&p.name);
        if found {
            commands.spawn((theme.text(label, 15.0, theme.text, FontRole::Body), Node { flex_grow: 1.0, ..default() }, ChildOf(row)));
            ui_theme::spawn_button(&mut commands, row, &theme, "Travel", MapAct::Travel(p.name.clone()), false, 11.0);
        } else {
            commands.spawn((theme.text(format!("{label} (undiscovered)"), 15.0, theme.dim, FontRole::BodyItalic), ChildOf(row)));
        }
    }

    // Canvas: a schematic top-down plot of `current`'s points (see the module doc on scope).
    let canvas = commands.spawn((Canvas, Node { flex_grow: 1.0, overflow: Overflow::clip(), ..default() }, BackgroundColor(Color::srgb(0.05, 0.05, 0.06)), ChildOf(body))).id();
    for p in points.0.iter().filter(|p| p.world_name == current) {
        let found = discovery.is_discovered(&p.name);
        let icon = if found { icons.discovered.clone() } else { icons.undiscovered.clone() };
        let mut e = commands.spawn((PointMark(p.pos), Node { position_type: PositionType::Absolute, width: px(16), height: px(16), ..default() }, ChildOf(canvas)));
        match icon {
            Some(icon) => {
                e.insert(ImageNode { color: if found { Color::WHITE } else { Color::srgb(0.45, 0.45, 0.45) }, ..ImageNode::new(icon) });
            }
            None => {
                e.insert(BackgroundColor(if found { Color::srgb(0.2, 1.0, 0.4) } else { Color::srgb(0.4, 0.4, 0.4) }));
            }
        }
    }
    let mut player = commands.spawn((PlayerMark, Node { position_type: PositionType::Absolute, width: px(18), height: px(18), ..default() }, ChildOf(canvas)));
    match &icons.player {
        Some(icon) => {
            player.insert(ImageNode::new(icon.clone()));
        }
        None => {
            player.insert(BackgroundColor(Color::srgb(1.0, 0.85, 0.2)));
        }
    }
}

/// Human label from a `FastTravelLocations` key (`FT_HW_ClockTowerCourtyard` -> "Clock Tower
/// Courtyard"): strips the common prefixes and splits CamelCase / underscores.
pub(crate) fn display_name(raw: &str) -> String {
    let s = raw.trim_start_matches("FT_").trim_start_matches("HW_").trim_start_matches("OL_").replace('_', " ");
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && c.is_uppercase() && s.as_bytes().get(i.wrapping_sub(1)).is_some_and(|b| (*b as char).is_lowercase()) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// World-space bounds of `current`'s points (padded), for the canvas projection.
fn world_bounds(points: &FlooPoints, world: &str) -> (Vec3, Vec3) {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for p in points.0.iter().filter(|p| p.world_name == world) {
        lo = lo.min(p.pos);
        hi = hi.max(p.pos);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (Vec3::ZERO, Vec3::ONE);
    }
    let pad = (hi - lo).max(Vec3::splat(10.0)) * 0.1;
    (lo - pad, hi + pad)
}

/// Pan (drag) and zoom (wheel) over the canvas, and every frame: places the player, other
/// players and every point marker by position.
pub(super) fn update_canvas(
    mut state: ResMut<MapState>,
    scroll: Res<AccumulatedMouseScroll>,
    mouse: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    points: Res<FlooPoints>,
    canvas: Query<(Entity, &ComputedNode), With<Canvas>>,
    mut point_marks: Query<(&PointMark, &mut Node), (Without<PlayerMark>, Without<OtherMark>)>,
    mut player_mark: Query<&mut Node, (With<PlayerMark>, Without<PointMark>, Without<OtherMark>)>,
    other_marks: Query<Entity, With<OtherMark>>,
    mut commands: Commands,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    others: Query<&GlobalTransform, With<RemoteAvatar>>,
    icons: Res<FlooIcons>,
) {
    if !state.open {
        return;
    }
    let Ok((canvas_e, node)) = canvas.single() else { return };
    let size = node.size();
    if size.x <= 1.0 || size.y <= 1.0 {
        return;
    }
    if mouse.just_pressed(MouseButton::Left) {
        state.dragging = true;
    }
    if mouse.just_released(MouseButton::Left) {
        state.dragging = false;
    }
    if state.dragging {
        state.pan += motion.delta;
    }
    let lines = match scroll.unit {
        MouseScrollUnit::Line => scroll.delta.y,
        MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
    };
    if lines != 0.0 {
        state.zoom = (state.zoom_or_default() * (1.0 + lines * 0.1)).clamp(0.5, 4.0);
    }
    let zoom = state.zoom_or_default();
    let pan = state.pan;
    let (lo, hi) = world_bounds(&points, &state.world);
    let extent = (hi - lo).max(Vec3::splat(0.01));
    let project = |pos: Vec3| -> Vec2 {
        let n = Vec2::new((pos.x - lo.x) / extent.x, (pos.z - lo.z) / extent.z);
        Vec2::new(n.x * size.x, (1.0 - n.y) * size.y) * zoom + pan - (size * (zoom - 1.0) * 0.5)
    };
    // Floo point markers: spawned once per tab ([`rebuild`]), repositioned every frame so
    // pan/zoom stays live without rebuilding the list.
    for (PointMark(pos), mut node) in &mut point_marks {
        let p = project(*pos) - Vec2::splat(8.0);
        node.left = px(p.x);
        node.top = px(p.y);
    }
    if let (Ok(mut node), Ok(gt)) = (player_mark.single_mut(), local.single()) {
        let p = project(gt.translation()) - Vec2::splat(9.0);
        node.left = px(p.x);
        node.top = px(p.y);
    }
    // Other players: rebuilt every frame (few entities; simpler than tracking join/leave here).
    for e in &other_marks {
        commands.entity(e).despawn();
    }
    for gt in &others {
        let p = project(gt.translation()) - Vec2::splat(7.0);
        let mut e = commands.spawn((OtherMark, Node { position_type: PositionType::Absolute, width: px(14), height: px(14), left: px(p.x), top: px(p.y), ..default() }, ChildOf(canvas_e)));
        match &icons.other {
            Some(icon) => {
                e.insert(ImageNode { color: Color::srgb(0.6, 0.8, 1.0), ..ImageNode::new(icon.clone()) });
            }
            None => {
                e.insert(BackgroundColor(Color::srgb(0.6, 0.8, 1.0)));
            }
        }
    }
}

/// Every frame: the carried Floo Powder count, plus a just-blocked trip's reason for a few
/// seconds ([`BlockedFeedback`], set by [`clicks`]).
pub(super) fn update_header(time: Res<Time>, mut feedback: ResMut<BlockedFeedback>, inv: Option<Res<crate::inventory::PlayerInventory>>, mut label: Query<&mut Text, With<PowderLabel>>) {
    if let Some((_, left)) = &mut feedback.0 {
        *left -= time.delta_secs();
        if *left <= 0.0 {
            feedback.0 = None;
        }
    }
    let Ok(mut text) = label.single_mut() else { return };
    let powder = super::powder_count(inv.as_deref());
    **text = match &feedback.0 {
        Some((why, _)) => format!("Floo Powder: {powder}   —   {why}"),
        None => format!("Floo Powder: {powder}"),
    };
}
