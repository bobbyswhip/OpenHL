//! HL's map + Floo screen: HL's 3D papercraft map scene ([`super::map3d`]: `UI_MapOverland` /
//! `UI_MapHogwarts` / `UI_MapHogsmeade`, filmed by HL's own map camera parameters) under HL's map
//! screen chrome `UI_BP_OverlandMapScreen` (its Floo list of `UI_BP_FastTravelButton`s, the
//! Hogwarts / Hogsmeade map buttons, the map tooltip), with HL's map icons on top: the layered
//! Floo seal (`UI_T_FastTravelSeal_Back` + `UI_T_FastTravelSealFront`; undiscovered
//! `UI_T_Fireplaces_Undiscovered`), HL's player blip (turned to the player's heading) and other
//! players (`UI_T_PlayerLocation`).
//! Driven by [`MapState`] (`M`, the bot's `openmap`, `--open-ui map`); every travel is the same
//! `FlooTravelRequest` (server-authoritative, docs/design/floo-map.md).
//!
//! Feel (HL's `DT_MCP_*`): drag pans the camera's focus over the map with a flick that decays
//! by HL's `MoveDecelerationFactorMouseFlick`; the wheel moves the camera between HL's radius
//! limits (pitch rises toward top-down as it pulls out, `LimitPitchBasedOnRadius`); right-drag
//! turns it within HL's yaw limits. The map opens centred on the player. Click a fireplace or a
//! list entry to select it (HL's tooltip shows its name, description and the travel rule),
//! click again to travel.
//!
//! World ↔ map: the papercraft scenes are miniatures in their own level space; HL keeps the
//! mapping in native code, so it is calibrated here per scene ([`cal`]) against named landmarks.
//! Until a scene has loaded (or if it cannot be read) the screen falls back to HL's 2D painted
//! overland map (`UI_T_MiniMap_Overland_2048_D`, the minimap art, [`CAL`]).

use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::build::{HlInstance, desired_size, set_opacity, set_shown, set_text, spawn_widget};
use super::map3d::{Map3d, MapScene};
use super::mapdata::{IconKind, MapData, TierShow, tier_for};
use crate::camera::LocalPlayer;
use crate::floo::{FlooPoints, discovery::Discovery, map_ui::MapState, powder_count, travel::FlooTravelRequest, travel_reason};
use crate::ui_theme::UiTheme;
use shared::movement::FLOAT_HEIGHT;

pub const MAP_SCREEN: &str = "UI_BP_OverlandMapScreen";
pub const FT_BUTTON: &str = "UI_BP_FastTravelButton";
/// HL's region / wing name label on the map (`IconName` over its `TextShadow`).
pub const LABEL: &str = "UI_BP_MapIconWidget";
/// HL's field-guide map filter row (`FilterIcon` + `FilterTitle`) and its tick (`blip` / `marked`).
pub const FILTER_ITEM: &str = "UI_BP_MapFilterItem";
pub const FILTER_BLIP: &str = "UI_BP_FilterCateroyBlip";
/// HL's screen legend: the bar (`ParentLegendPanel`) and its key-hint items.
pub const LEGEND_BAR: &str = "UI_BP_LegendBar";
pub const LEGEND_ITEM: &str = "UI_BP_LegendItem";
/// The map's key hints (HL's glyphs `UI_T_cbi_Mouse_*` / `UI_T_cbi_Keyboard_*`).
const LEGEND: [(&[&str], &str); 6] = [(&["Mouse_LeftClick"], "Select / Travel"), (&["Mouse"], "Pan"), (&["Mouse_RightClick"], "Rotate"), (&["Mouse_Wheel"], "Zoom"), (&["F"], "Floo Flames"), (&["M"], "Close")];
const LEGEND_KEYS: [&str; 6] = ["Mouse_LeftClick", "Mouse", "Mouse_RightClick", "Mouse_Wheel", "F", "M"];
/// `F` shows / hides HL's Floo list (closed by default: the map is the screen; the list held a
/// third of it, ui-3).
const LIST_KEY: KeyCode = KeyCode::KeyF;
pub const OVERLAND_TEX: &str = "/Game/UI/HUD/MiniMap/MiniMapTiles/Overland/UI_T_MiniMap_Overland_2048_D";
const ICON_SEAL_BACK: &str = "/Game/UI/Icons/Map/UI_T_FastTravelSeal_Back";
const ICON_SEAL_FRONT: &str = "/Game/UI/Icons/Map/UI_T_FastTravelSealFront";
const ICON_FLOO: &str = "/Game/UI/Icons/Map/UI_T_Fireplaces";
const ICON_FLOO_OFF: &str = "/Game/UI/Icons/Map/UI_T_Fireplaces_Undiscovered";
const ICON_PLAYER: &str = "/Game/UI/Icons/Map/UI_T_HUD_Map_PlayerBlip";
pub(crate) const ICON_OTHER: &str = "/Game/UI/Icons/Map/UI_T_PlayerLocation";
/// HL's map icon colours (`UI_DT_ColorTable` rows `UI.Map.Icon.*`, NormalVision, linear).
const SEAL_UNLOCKED: Color = Color::linear_rgb(0.308974, 0.885417, 0.354876);
const SEAL_LOCKED: Color = Color::linear_rgb(0.401042, 0.401042, 0.401042);

/// HL's map dot (an icon's far-zoom form in `UI_DT_MapTIerTable`).
const ICON_DOT: &str = "/Game/UI/Icons/Map/UI_T_MiniMap_Pip";

/// Calibration of the 2D 2048 px overland art (fallback): (ue_x at px 0, ue_y at py 0, UE cm per px).
const CAL: (f32, f32, f32) = (-10000.0, -815500.0, 398.0);
const TEX_PX: f32 = 2048.0;

/// UE (x, y) cm → 2D overland art uv (0..1).
pub fn ue_to_map(ue: Vec2) -> Vec2 {
    Vec2::new((ue.x - CAL.0) / CAL.2 / TEX_PX, (ue.y - CAL.1) / CAL.2 / TEX_PX)
}

/// HL's map sounds (`ui_map_akb`, events under `/Game/WWise/Events/UI/Map`). Optional: the
/// preview has no audio.
fn map_sound(sfx: &mut Option<ResMut<Messages<crate::sfx::SfxEvent>>>, name: &'static str) {
    if let Some(m) = sfx.as_mut() {
        m.write(crate::sfx::SfxEvent::ui("ui_map_akb", crate::sfx::SfxTarget::Named { keyword: "ui/map", name }));
    }
}

/// World UE (x, y) cm → the papercraft scene's own level space UE (x, y) cm: `ue * scale + offset`.
/// HL keeps this in native code; fitted against landmarks present in both (docs/research/hl-ui-catalog.md "Map calibration").
#[derive(Clone, Copy, Debug)]
pub struct Cal {
    pub scale: Vec2,
    pub offset: Vec2,
}

/// The filter categories on when the map first opens: the places players travel to. Vaults,
/// dens and the sphinx puzzles are many and small; they start off (HL's filter rows turn them on).
fn default_filters() -> std::collections::BTreeSet<IconKind> {
    [IconKind::Dungeon, IconKind::Hamlet, IconKind::Bandit, IconKind::Astronomy, IconKind::Beast].into_iter().collect()
}

pub fn cal(scene: MapScene) -> Cal {
    match scene {
        // Fitted 2026-10-04 (see the catalogue's calibration notes).
        MapScene::Overland => Cal { scale: Vec2::splat(OVERLAND_SCALE), offset: OVERLAND_OFFSET },
        MapScene::Hogwarts => Cal { scale: Vec2::splat(HOGWARTS_SCALE), offset: HOGWARTS_OFFSET },
        MapScene::Hogsmeade => Cal { scale: Vec2::splat(HOGSMEADE_SCALE), offset: HOGSMEADE_OFFSET },
    }
}

/// `map_probe UI_MapOverland --fit`: RANSAC similarity of the scene's 11 papercraft hamlet clusters
/// against HL's 10 `FT_OL_Hamlet*` Floo points: 10/10 inliers, mean 1.7 m (map), rotation 0.1°;
/// the named castles land on their models (Arbroath→Clagmire 1.2 m, Chepstow→Rookwood 2.2 m,
/// Jerpoint→Poidsear 3.0 m, Falbarton 4.6 m). The scale matches the papercraft castle's own 0.0495.
const OVERLAND_SCALE: f32 = 0.049609;
const OVERLAND_OFFSET: Vec2 = Vec2::new(28.6, -231.8);
/// `UI_MapHogwarts` / `UI_MapHogsmeade` are built at world scale in world space (the castle's
/// `SM_Map_OL_*` sit at the real castle's coordinates; Hogsmeade's 20x models land on the village).
const HOGWARTS_SCALE: f32 = 1.0;
const HOGWARTS_OFFSET: Vec2 = Vec2::ZERO;
const HOGSMEADE_SCALE: f32 = 1.0;
const HOGSMEADE_OFFSET: Vec2 = Vec2::ZERO;

/// World UE (x, y) cm → the scene's stage-local ground point (Bevy metres, on the map's terrain).
pub fn world_to_stage(m: &Map3d, scene: MapScene, ue: Vec2) -> Vec3 {
    let c = cal(scene);
    let l = ue * c.scale + c.offset;
    let xz = Vec2::new(l.x * 0.01, l.y * 0.01);
    Vec3::new(xz.x, m.height(scene, xz), xz.y)
}

/// Inverse of [`world_to_stage`] on the ground plane (map clicks → world; waypoints next).
#[allow(dead_code)]
pub fn stage_to_world(scene: MapScene, xz: Vec2) -> Vec2 {
    let c = cal(scene);
    (xz * 100.0 - c.offset) / c.scale
}

#[derive(Resource, Default)]
pub struct HlMapUi {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    /// The full-screen map picture (the 3D scene's render target, or the 2D fallback art).
    art: Option<Entity>,
    art_is_3d: bool,
    /// Icon layer over the art (markers positioned in window px every frame).
    icons: Option<Entity>,
    player: Option<Entity>,
    others: Vec<Entity>,
    /// 2D fallback view: centre (uv) and zoom (1 = the whole texture fits the screen height).
    center: Vec2,
    zoom: f32,
    world: String,
    pub selected: Option<String>,
    key: u64,
    built_scale: f32,
    dragging: Option<MouseButton>,
    /// HL's Floo list is open (`F`).
    pub list_open: bool,
    /// Seconds since the screen opened (HL's open fade).
    opened: f32,
    /// The view was centred on the player for this opening.
    centred: bool,
    /// This opening already picked the tab the player stands in ([`world_tab`]).
    auto_tab: bool,
    /// HL's map filter state per icon category (`None` until first opened: HL's defaults).
    filters: Option<std::collections::BTreeSet<IconKind>>,
    /// A selected point-of-interest icon (index into [`MapData::icons`]).
    sel_icon: Option<usize>,
    /// The region whose info popup is open (`UI_BP_RegionInfo`).
    sel_region: Option<String>,
    /// uipreview: an icon to select by DB key once the map data is in.
    pending_icon: Option<String>,
    /// Our objectives on the map (HL's mission icons): the class in session and the next class
    /// today, from the server's timetable and clock.
    quests: Vec<QuestPin>,
    sel_quest: Option<usize>,
    /// HL's filter rows: category, the row (dimmed when off), its tick's `marked` image.
    filter_rows: Vec<(IconKind, Entity, Option<Entity>)>,
}

impl HlMapUi {
    /// The map screen is up.
    pub fn is_open(&self) -> bool {
        self.root.is_some()
    }
    /// The map waypoint the player is tracking: the point-of-interest icon selected on the map
    /// (it stays selected after the map closes, as HL's waypoint does) as its DB key and world
    /// UE (x, y) cm. Dungeon icons are keyed by `DungeonEntrances.DungeonName`.
    pub fn tracked<'a>(&self, data: &'a MapData) -> Option<(&'a str, Vec2)> {
        self.sel_icon.filter(|_| self.selected.is_none()).and_then(|i| data.icons.get(i)).map(|ic| (ic.key.as_str(), ic.ue))
    }
}

#[derive(Component, Clone, Debug)]
enum MAct {
    Point(String),
    World(&'static str),
    Icon(usize),
    Quest(usize),
    Filter(IconKind),
    Region(String),
}

/// One objective pin (see [`HlMapUi::quests`]).
#[derive(Clone, Debug, PartialEq)]
struct QuestPin {
    title: String,
    desc: String,
    ue: Vec2,
    /// HL's icon and its tier-table row.
    icon: &'static str,
    beacon: &'static str,
}

/// HL's mission icons (`/Game/UI/Icons/Map/`): the active objective and an assignment.
pub const ICON_ACTIVE: &str = "/Game/UI/Icons/Map/UI_T_ActiveMission";
pub const ICON_ASSIGNMENT: &str = "/Game/UI/Icons/Map/UI_T_MAP_Assignment_Mission";

/// The objectives as map pins (HL's active-mission / assignment icons).
fn class_pins(sync: &shared::school::SchoolSync, game: Option<&crate::daynight::GameTime>, data: &MapData) -> Vec<QuestPin> {
    super::mapdata::class_objectives(sync, game, data)
        .into_iter()
        .map(|o| QuestPin {
            title: o.title,
            desc: o.desc,
            ue: o.ue.truncate(),
            icon: if o.active { ICON_ACTIVE } else { ICON_ASSIGNMENT },
            beacon: if o.active { "ACTIVEMISSION/NONE" } else { "MISSIONASSIGNMENT/NONE" },
        })
        .collect()
}

/// A map icon at a world position (UE x, y cm).
#[derive(Component, Clone, Copy)]
struct MapPin(Vec2);

/// A region / wing name: placed after the icons, nudged so names never overlap (ui-10: the
/// Hogwarts wings' names ran into each other).
#[derive(Component)]
struct MapLabel {
    /// Characters in the name (its width estimate for de-overlapping).
    chars: usize,
}

pub fn register(app: &mut App) {
    super::map3d::register(app);
    app.init_resource::<HlMapUi>().add_message::<FlooTravelRequest>().add_systems(Update, (build, refresh, update_gating, clicks, pan_zoom, place).chain().in_set(crate::net::NetSet));
}

/// Where each name goes (centre, window px): at its anchor, or the nearest of a few steps up /
/// down that overlaps neither an already placed name nor an icon. `labels`: (anchor, chars),
/// sorted top to bottom; `scale`: design units -> px.
fn place_labels(labels: &[(Vec2, usize)], icons: &[Vec2], scale: f32) -> Vec<Vec2> {
    // HL's map label font: ~15 design px per capital, 34 tall; icons ~44 square.
    let (h, icon) = (34.0 * scale, 44.0 * scale);
    let mut placed: Vec<(Vec2, f32)> = vec![];
    let mut out = vec![];
    for &(anchor, chars) in labels {
        let w = (chars as f32 * 15.0 + 16.0) * scale;
        let clear = |p: Vec2| {
            placed.iter().all(|(q, qw)| (q.x - p.x).abs() >= (w + qw) * 0.5 || (q.y - p.y).abs() >= h)
                && icons.iter().all(|i| (i.x - p.x).abs() >= (w + icon) * 0.5 || (i.y - p.y).abs() >= (h + icon) * 0.5)
        };
        // Candidates around the anchor, nearest first: rows of `h` up / down, columns of 80 px
        // left / right. The least-overlapping one wins when none is fully clear (dense castle).
        let mut cands: Vec<Vec2> = vec![];
        for dy in -4..=4 {
            for dx in -4..=4 {
                cands.push(anchor + Vec2::new(dx as f32 * 80.0 * scale, dy as f32 * h));
            }
        }
        cands.sort_by(|a, b| a.distance(anchor).total_cmp(&b.distance(anchor)));
        let overlap = |p: Vec2| -> usize {
            placed.iter().filter(|(q, qw)| (q.x - p.x).abs() < (w + qw) * 0.5 && (q.y - p.y).abs() < h).count() * 4
                + icons.iter().filter(|i| (i.x - p.x).abs() < (w + icon) * 0.5 && (i.y - p.y).abs() < (h + icon) * 0.5).count()
        };
        let p = cands.iter().copied().find(|p| clear(*p)).unwrap_or_else(|| cands.iter().copied().min_by_key(|p| overlap(*p)).unwrap_or(anchor));
        placed.push((p, w));
        out.push(p);
    }
    out
}

fn scene_of(st: &HlMapUi) -> MapScene {
    MapScene::from_world(&st.world)
}

/// Live (every-frame) parts of the screen that change without a structural rebuild: the carried
/// Floo Powder count (always shown) and, for a selected discovered point, whether a trip there is
/// currently blocked (the tooltip's hint line, which [`refresh`] otherwise only sets once per
/// selection change).
fn update_gating(
    mut commands: Commands,
    st: Res<HlMapUi>,
    ui: Res<HlUi>,
    points: Option<Res<FlooPoints>>,
    discovery: Option<Res<Discovery>>,
    inv: Option<Res<crate::inventory::PlayerInventory>>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
) {
    let Some(inst) = st.inst.clone() else { return };
    let powder = powder_count(inv.as_deref());
    if let Some(t) = inst.get("FastTravelList/FastTravelListTitle") {
        let base = ui.loc("FastTravel_Title").unwrap_or("Floo Flames Locations");
        set_text(&mut commands, t, format!("{base}   (Floo Powder: {powder})"));
    }
    let (Some(points), Some(discovery), Some(name)) = (points, discovery, &st.selected) else { return };
    if !discovery.is_discovered(name) {
        return; // `refresh`'s own "not yet discovered" hint already covers this case.
    }
    let Some(point) = points.0.iter().find(|p| &p.name == name) else { return };
    let Ok(gt) = local.single() else { return };
    let feet = gt.translation() - Vec3::Y * FLOAT_HEIGHT;
    let reason = travel_reason(feet, &points, &discovery.points, powder, point);
    if let Some(e) = inst.get("mapToolTip/tooltipDesc") {
        let desc = ui.loc(&format!("{name}_desc")).map(str::to_owned).unwrap_or_default();
        let cost = crate::floo::data::floo_cost(&point.world_name, feet.distance(point.pos));
        let hint = reason.unwrap_or_else(|| format!("Click again to travel by Floo Flame ({cost} Floo Powder)"));
        set_text(&mut commands, e, if desc.is_empty() { hint } else { format!("{desc}\n\n{hint}") });
    }
}

fn window(win: &Query<&Window, With<PrimaryWindow>>) -> (Vec2, f32) {
    win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0))
}

fn build(
    mut commands: Commands,
    mut st: ResMut<HlMapUi>,
    state: Option<Res<MapState>>,
    mut ui: ResMut<HlUi>,
    mut m3: ResMut<Map3d>,
    theme: Res<UiTheme>,
    time: Res<Time<Real>>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut sfx: Option<ResMut<Messages<crate::sfx::SfxEvent>>>,
    data: Res<MapData>,
    (points, local, ws): (Option<Res<FlooPoints>>, Query<&GlobalTransform, With<LocalPlayer>>, Option<Res<crate::world::stream::WorldStream>>),
) {
    let open = state.as_ref().is_some_and(|s| s.open);
    let (wsize, sf) = window(&win);
    let scale = ui.dpi_scale(wsize, sf);
    // Warm the overland scene as soon as the screens exist (decoded off-thread, a few seconds),
    // so the first `M` opens straight onto HL's map.
    m3.request(MapScene::Overland);
    if !open || (st.root.is_some() && (scale - st.built_scale).abs() > 0.01) {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.art = None;
        st.icons = None;
        st.player = None;
        st.others.clear();
        if !open {
            m3.want = None;
            st.centred = false;
            st.auto_tab = false;
            return;
        }
    }
    // Owner's playtest (2026-10-12, "I couldn't find a Floo place"): the screen always opened
    // on the Overland tab, which leaves out the castle's and village's own flames, so a player
    // in the castle saw none of the 35 Hogwarts flames. It opens on the tab the player stands in
    // (selections kept: a tracked waypoint stays tracked).
    if !st.auto_tab
        && let Ok(me) = local.single()
    {
        st.auto_tab = true;
        let tab = points.as_deref().map_or("Overland", |p| world_tab(&p.0, me.translation()));
        if st.world != tab {
            st.world = tab.to_owned();
            st.centred = false;
            st.zoom = if tab == "Overland" { 1.0 } else { 6.0 };
        }
        // The flat fallback art opens on the player too (the 3D scene centres itself).
        st.center = ue_to_map(bevy_to_ue(me.translation(), origin(&ws))).clamp(Vec2::ZERO, Vec2::ONE);
    }
    if st.world.is_empty() {
        st.world = "Overland".into();
    }
    let scene = scene_of(&st);
    m3.request(scene);
    m3.want = Some(scene).filter(|s| m3.ready(*s));
    if st.root.is_some() {
        st.opened += time.delta_secs();
        return;
    }
    ui.request(MAP_SCREEN);
    ui.request(FT_BUTTON);
    ui.request(LABEL);
    ui.request(FILTER_ITEM);
    ui.request(FILTER_BLIP);
    ui.request(LEGEND_BAR);
    ui.request(LEGEND_ITEM);
    ui.request_images([OVERLAND_TEX, ICON_SEAL_BACK, ICON_SEAL_FRONT, ICON_FLOO, ICON_FLOO_OFF, ICON_PLAYER, ICON_OTHER, ICON_DOT, ICON_ACTIVE, ICON_ASSIGNMENT]);
    ui.request_images(data.icons.iter().map(|i| i.icon.as_str()).chain(IconKind::ALL.iter().map(|k| k.legend_icon())));
    if !theme.settled() || ui.ready(MAP_SCREEN).is_none() || ui.ready(FT_BUTTON).is_none() || ui.ready(FILTER_ITEM).is_none() || ui.ready(FILTER_BLIP).is_none() || ui.ready(LEGEND_BAR).is_none() || ui.ready(LEGEND_ITEM).is_none() || !super::build::keys_ready(&mut ui, &LEGEND_KEYS) || ui.image(OVERLAND_TEX).is_none() {
        return;
    }
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), overflow: Overflow::clip(), ..default() }, BackgroundColor(super::map3d::MAP_PAPER), GlobalZIndex(500), Name::new("HL map screen")))
        .id();
    let art = commands.spawn((Node { position_type: PositionType::Absolute, ..default() }, Name::new("HL map art"), ChildOf(root))).id();
    let icons = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, Name::new("HL map icons"), ChildOf(root))).id();
    if st.zoom <= 0.0 {
        st.center = Vec2::splat(0.5);
        st.zoom = 1.0;
    }
    let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, MAP_SCREEN, Some(root), None, scale, sf) else { return };
    for show in ["HogwartsButton", "HogsmeadeButton"] {
        if let Some(e) = inst.get(show) {
            set_shown(&mut commands, e, true);
            set_opacity(&mut commands, e, 1.0);
        }
    }
    for (w, label_key, fallback) in [("Hogwarts", "Hogwarts", "Hogwarts"), ("Hogsmeade", "Hogsmeade", "Hogsmeade")] {
        let b = format!("{w}Button");
        if let Some(t) = inst.get(&format!("{b}/buttonName")) {
            set_text(&mut commands, t, ui.loc(label_key).unwrap_or(fallback).to_uppercase());
        }
        if let Some(btn) = inst.get(&format!("{b}/mapButton")) {
            commands.entity(btn).insert(MAct::World(if w == "Hogwarts" { "Hogwarts" } else { "Hogsmeade" }));
        }
        for hide in ["highlightBorder", "MissionsAvailable"] {
            if let Some(e) = inst.get(&format!("{b}/{hide}")) {
                set_shown(&mut commands, e, false);
            }
        }
    }
    if let Some(t) = inst.get("FastTravelList/FastTravelListTitle") {
        set_text(&mut commands, t, ui.loc("FastTravel_Title").unwrap_or("Floo Flames Locations"));
    }
    // HL's map filters (the field guide's map page lists them beside the map): one
    // `UI_BP_MapFilterItem` per category with HL's icon, ticked by `UI_BP_FilterCateroyBlip`.
    st.filter_rows.clear();
    let panel = commands
        .spawn((
            // Right edge, below HL's region popup (top right) and above its tooltip (bottom right).
            Node { position_type: PositionType::Absolute, right: px(40.0 * scale), top: percent(36.0), flex_direction: FlexDirection::Column, row_gap: px(6.0 * scale), ..default() },
            ZIndex(20),
            Name::new("HL map filters"),
            ChildOf(root),
        ))
        .id();
    let item = desired_size(&ui, FILTER_ITEM).max(Vec2::new(300.0, 44.0));
    let blip = desired_size(&ui, FILTER_BLIP).max(Vec2::splat(28.0)).min(Vec2::splat(44.0));
    for k in IconKind::ALL {
        let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(8.0 * scale), ..default() }, Button, MAct::Filter(k), ChildOf(panel))).id();
        let marked = spawn_widget(&mut commands, &ui, &theme, FILTER_BLIP, Some(row), Some(Node { width: px(blip.x * scale), height: px(blip.y * scale), flex_shrink: 0.0, ..default() }), scale, sf).and_then(|(_, b)| b.get("marked"));
        let mut dim = row;
        if let Some((holder, f)) = spawn_widget(&mut commands, &ui, &theme, FILTER_ITEM, Some(row), Some(Node { width: px(item.x * scale), height: px(item.y * scale), flex_shrink: 0.0, ..default() }), scale, sf) {
            dim = holder;
            if let Some(t) = f.get("FilterTitle") {
                set_text(&mut commands, t, k.label());
            }
            if let (Some(e), Some((i, _))) = (f.get("FilterIcon"), ui.image(k.legend_icon())) {
                super::build::set_image(&mut commands, e, i);
            }
        }
        st.filter_rows.push((k, dim, marked));
    }
    // HL's legend bar along the bottom: the map's mouse / key hints.
    let bar_size = desired_size(&ui, LEGEND_BAR);
    let bar_holder = Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(24.0 * scale), height: px(bar_size.y.max(60.0) * scale), justify_content: JustifyContent::Center, ..default() };
    if let Some((h, bar)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_BAR, Some(root), Some(bar_holder), scale, sf) {
        commands.entity(h).insert(ZIndex(20));
        if let Some(panel) = bar.get("LegendBox/NewLegendContainer").or_else(|| bar.get("NewLegendContainer")).or_else(|| bar.get("ParentLegendPanel")) {
            for (keys, label) in LEGEND {
                if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, sf) {
                    super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
                }
            }
        }
    }
    st.root = Some(root);
    map_sound(&mut sfx, "UI_Map_Toggle_Map_Shown");
    st.inst = Some(inst);
    st.art = Some(art);
    st.art_is_3d = false;
    st.icons = Some(icons);
    st.built_scale = scale;
    st.key = 0;
    st.opened = 0.0;
}

/// Floo points within this of the player decide which map tab opens (m).
const TAB_NEAR_M: f32 = 250.0;

/// The map tab for a player at `at` (Bevy space): the world of the nearest Floo point within
/// [`TAB_NEAR_M`] when that is the castle or the village (their flames are only on their own
/// tab), else the Overland.
pub fn world_tab(points: &[crate::floo::data::FlooPoint], at: Vec3) -> &'static str {
    let near = points.iter().map(|p| (p, p.pos.distance(at))).filter(|(_, d)| *d <= TAB_NEAR_M).min_by(|a, b| a.1.total_cmp(&b.1));
    match near.map(|(p, _)| p.world_name.as_str()) {
        Some("Hogwarts") => "Hogwarts",
        Some("Hogsmeade") => "Hogsmeade",
        _ => "Overland",
    }
}

/// HL's display name of a Floo point (its `FastTravelLocations` key is a string key too).
pub fn point_name(ui: &HlUi, key: &str) -> String {
    ui.loc(key).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| crate::floo::map_ui::display_name(key))
}

/// HL's display name of a map point of interest: its localisation key when HL has one, else the
/// DB key made readable (`HM_ThreeBroomsticks` -> "Three Broomsticks", `Hamlet_Aranshire_HN_BD` ->
/// "Aranshire", `BC_LRG_Chepstow_X=..` -> "Chepstow").
pub fn icon_name(ui: &HlUi, key: &str) -> String {
    if let Some(s) = ui.loc(key).map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_owned();
    }
    readable_key(key)
}

/// HL's display name of a region / castle wing (`HogwartsValleyRegion`, `TheAstronomyWing`).
pub fn region_name(ui: &HlUi, key: &str) -> String {
    if let Some(s) = ui.loc(key).map(str::trim).filter(|s| !s.is_empty()) {
        return s.to_owned();
    }
    let mut out = String::new();
    for (i, c) in key.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn readable_key(key: &str) -> String {
    let parts: Vec<&str> = key.split('_').collect();
    let word = match parts.first().copied() {
        Some("HM") | Some("Hamlet") => parts.get(1).copied(),
        Some("BC") => parts.iter().skip(1).copied().find(|p| !matches!(*p, "S" | "LRG" | "MED" | "SML" | "Light" | "Heavy")),
        _ => None,
    }
    .unwrap_or(key);
    let mut out = String::new();
    for (i, c) in word.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out.replace(" n ", " & ")
}

/// One HL map icon: stacked layers (HL composes the Floo seal from back + front).
fn spawn_icon(commands: &mut Commands, ui: &HlUi, parent: Entity, layers: &[(&str, Color)], size: f32, z: i32, extra: impl Bundle) -> Entity {
    let e = commands
        .spawn((Node { position_type: PositionType::Absolute, width: px(size), height: px(size), display: Display::None, ..default() }, UiTransform::from_translation(Val2::percent(-50.0, -50.0)), ZIndex(z), extra, ChildOf(parent)))
        .id();
    let mut any = false;
    for (path, color) in layers {
        if let Some((i, _)) = ui.image(path) {
            commands.spawn((ImageNode { color: *color, ..ImageNode::new(i) }, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, ChildOf(e)));
            any = true;
        }
    }
    if !any {
        commands.entity(e).insert(BackgroundColor(layers.first().map_or(Color::WHITE, |l| l.1)));
    }
    e
}

fn refresh(
    mut commands: Commands,
    mut st: ResMut<HlMapUi>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    m3: Res<Map3d>,
    points: Option<Res<FlooPoints>>,
    discovery: Option<Res<Discovery>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    win: Query<&Window, With<PrimaryWindow>>,
    data: Res<MapData>,
    (school, game, quest_pins): (Option<Res<crate::school::SchoolView>>, Option<Res<crate::daynight::GameTime>>, Option<Res<super::questhud::QuestPins>>),
    group_pins: Option<Res<super::groups::GroupPins>>,
) {
    let (Some(inst), Some(art), Some(icons), Some(points), Some(discovery)) = (st.inst.clone(), st.art, st.icons, points, discovery) else { return };
    let mut quests = school.as_ref().and_then(|s| s.sync.as_ref()).map(|sync| class_pins(sync, game.as_deref(), &data)).unwrap_or_default();
    // The tracked quest objective (docs/design/rp-loop.md), as HL's active-mission pin.
    let o = origin(&ws);
    quests.extend(quest_pins.iter().flat_map(|p| p.0.iter()).map(|(title, desc, at)| QuestPin { title: title.clone(), desc: desc.clone(), ue: bevy_to_ue(*at, o), icon: ICON_ACTIVE, beacon: "ACTIVEMISSION/NONE" }));
    // Social pass: study group mates and my mentor, as HL's other-player icon.
    quests.extend(group_pins.iter().flat_map(|p| p.0.iter()).map(|(name, at)| QuestPin { title: name.clone(), desc: String::new(), ue: bevy_to_ue(*at, o), icon: ICON_OTHER, beacon: "ACTIVEMISSION/NONE" }));
    if quests != st.quests {
        st.quests = quests;
        st.sel_quest = None;
    }
    if st.filters.is_none() {
        st.filters = Some(default_filters());
    }
    if let Some(k) = st.pending_icon.clone()
        && let Some(i) = data.icons.iter().position(|i| i.key == k)
    {
        st.pending_icon = None;
        st.sel_icon = Some(i);
        st.selected = None;
        if let (Some(f), Some(k)) = (st.filters.as_mut(), data.icons[i].kind) {
            f.insert(k);
        }
    }
    let (_, sf) = window(&win);
    let scale = st.built_scale;
    let use_3d = m3.want.is_some() && m3.target.is_some();
    // HL's zoom tier (`UI_DT_MapTIerTable`: 5 closest .. 1 furthest) picks icon / dot / hidden
    // per icon type. The flat fallback art shows the middle tier.
    let tier = if use_3d { tier_for(m3.view.radius, m3.params(scene_of(&st)).radius_limit) } else { 3 };
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (points.0.len(), discovery.points.len(), &st.world, &st.selected, ui.image(ICON_SEAL_FRONT).is_some(), use_3d, st.list_open).hash(&mut h);
        (data.icons.len(), &st.filters, st.sel_icon, data.icons.iter().filter(|i| ui.image(&i.icon).is_some()).count()).hash(&mut h);
        // `dungeons.disabled` (replicated): a sealed entrance's icon goes when the list changes.
        shared::net::dungeon_tuning::DISABLED.get().hash(&mut h);
        (data.labels(scene_of(&st)).len(), ui.ready(LABEL).is_some(), &st.sel_region, tier, data.tiers.len()).hash(&mut h);
        (st.quests.iter().map(|q| (&q.title, &q.desc)).collect::<Vec<_>>(), st.sel_quest).hash(&mut h);
        h.finish()
    };
    if key == st.key {
        return;
    }
    st.key = key;
    // The map picture: HL's 3D scene once it is up, else the 2D overland art.
    if use_3d != st.art_is_3d || st.key != 0 {
        let img = if use_3d { m3.target.clone() } else { ui.image(OVERLAND_TEX).map(|i| i.0) };
        if let Some(img) = img {
            commands.entity(art).insert(ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(img) });
        }
        st.art_is_3d = use_3d;
    }
    let origin = origin(&ws);
    // Markers.
    commands.entity(icons).despawn_children();
    let size = 44.0 * scale;
    for p in &points.0 {
        // Each map shows its own flames: the castle's ~30 and the village's crowded the overland
        // map's Hogwarts corner (ui-3); they are on the Hogwarts / Hogsmeade maps.
        if p.world_name != st.world && !(st.world == "Overland" && p.world_name.is_empty()) {
            continue;
        }
        let found = discovery.is_discovered(&p.name);
        let selected = st.selected.as_deref() == Some(p.name.as_str());
        // The castle / village maps always show their Floo flames (HL's per-map tier tables do;
        // ours holds only the overland table, which hid them at the sub-maps' zoom: ui-3).
        let show = if selected || (st.world != "Overland" && p.world_name == st.world) { TierShow::Icon } else { data.show(if found { "FASTTRAVEL/FAST_TRAVEL_UNLOCKED" } else { "FASTTRAVEL/FAST_TRAVEL_LOCKED" }, tier) };
        if show == TierShow::Hidden {
            continue;
        }
        if show == TierShow::Dot {
            spawn_icon(&mut commands, &ui, icons, &[(ICON_DOT, Color::WHITE)], size * 0.3, 1, (Button, MAct::Point(p.name.clone()), MapPin(bevy_to_ue(p.pos, origin))));
            continue;
        }
        let s = if selected { size * 1.3 } else { size };
        // HL tints its white seal art from `UI_DT_ColorTable` (`UI.Map.Icon.FastTravelUnlocked`
        // green / `FastTravelLocked` grey, linear colours); the front emblem stays white.
        let layers: Vec<(&str, Color)> = if found { vec![(ICON_SEAL_BACK, SEAL_UNLOCKED), (ICON_SEAL_FRONT, Color::WHITE)] } else { vec![(ICON_SEAL_BACK, SEAL_LOCKED), (ICON_FLOO_OFF, Color::WHITE)] };
        let ue = bevy_to_ue(p.pos, origin);
        spawn_icon(&mut commands, &ui, icons, &layers, if found { s } else { s * 0.8 }, if selected { 4 } else if found { 3 } else { 2 }, (Button, MAct::Point(p.name.clone()), MapPin(ue)));
    }
    // The filter rows' state.
    for (k, row, marked) in st.filter_rows.clone() {
        let on = st.filters.as_ref().is_some_and(|f| f.contains(&k));
        set_opacity(&mut commands, row, if on { 1.0 } else { 0.55 });
        if let Some(m) = marked {
            set_shown(&mut commands, m, on);
        }
    }
    // HL's region / wing names (`UI_BP_MapIconWidget`), over the icons (HL draws names above them).
    // Overland region names follow HL's tier rule (`REGION/NONE`: names at tier 1, pulled out).
    let names_on = scene_of(&st) != MapScene::Overland || data.tiers.get("REGION/NONE").is_none_or(|r| r.name & (1 << (tier - 1)) != 0);
    if ui.ready(LABEL).is_some() && names_on {
        for (key, ue) in data.labels(scene_of(&st)) {
            let shown = data.regions.iter().find(|r| r.key == key).and_then(|r| ui.loc(&r.loc_key)).map(str::to_owned).unwrap_or_else(|| region_name(&ui, &key));
            let chars = shown.chars().count();
            let holder = commands.spawn((Node { position_type: PositionType::Absolute, display: Display::None, ..default() }, UiTransform::from_translation(Val2::percent(-50.0, -50.0)), ZIndex(7), MapPin(ue), MapLabel { chars }, Button, MAct::Region(key.clone()), ChildOf(icons))).id();
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LABEL, Some(holder), None, scale, sf)
                && let Some(t) = l.get("IconName")
            {
                set_text(&mut commands, t, shown.to_uppercase());
            }
        }
    }
    // HL's points of interest (shops, hamlets, camps, dens, ...), by the filter categories.
    let on = st.filters.clone().unwrap_or_default();
    for (i, ic) in data.icons.iter().enumerate() {
        if ic.kind.is_some_and(|k| !on.contains(&k)) || (ic.kind == Some(IconKind::Dungeon) && shared::net::dungeon_sealed(&ic.key, &ic.key)) {
            continue;
        }
        let selected = st.sel_icon == Some(i);
        // HL only draws the POIs you have found; we don't track discovery per POI, so far out
        // (tiers 1-3) they are dots, not icons (ui-10: a carpet of icons at the opening zoom).
        let show = match data.show(ic.beacon, tier) {
            TierShow::Icon if tier <= 3 => TierShow::Dot,
            s => s,
        };
        match if selected { TierShow::Icon } else { show } {
            TierShow::Hidden => {}
            TierShow::Dot => {
                spawn_icon(&mut commands, &ui, icons, &[(ICON_DOT, Color::WHITE)], size * 0.3, 1, (Button, MAct::Icon(i), MapPin(ic.ue)));
            }
            TierShow::Icon => {
                let s = size * if selected { 0.95 } else { 0.72 };
                spawn_icon(&mut commands, &ui, icons, &[(ic.icon.as_str(), Color::WHITE)], s, if selected { 4 } else { 1 }, (Button, MAct::Icon(i), MapPin(ic.ue)));
            }
        }
    }
    // Our objectives (HL's mission icons, HL's tier rule for them: active always, assignments
    // from tier 2 in).
    for (i, q) in st.quests.clone().into_iter().enumerate() {
        let selected = st.sel_quest == Some(i);
        if !selected && data.show(q.beacon, tier) == TierShow::Hidden {
            continue;
        }
        spawn_icon(&mut commands, &ui, icons, &[(q.icon, Color::WHITE)], size * if selected { 1.1 } else { 0.9 }, 5, (Button, MAct::Quest(i), MapPin(q.ue)));
    }
    st.player = Some(spawn_icon(&mut commands, &ui, icons, &[(ICON_PLAYER, Color::WHITE)], size * 1.1, 6, ()));
    st.others.clear();

    // HL's Floo list: this tab's points, discovered first, by name.
    if let Some(e) = inst.get("FastTravelList") {
        set_shown(&mut commands, e, st.list_open);
        set_opacity(&mut commands, e, 1.0);
    }
    if let Some(list) = inst.get("FastTravelList/locationList").filter(|_| st.list_open) {
        commands.entity(list).despawn_children();
        // Fits the screen and scrolls with the wheel (ui-10: 14+ flames ran off the bottom).
        let max_h = px(720.0 * scale);
        commands.entity(list).entry::<Node>().and_modify(move |mut n| {
            n.max_height = max_h;
            n.overflow = Overflow::scroll_y();
        });
        commands.entity(list).try_insert((ScrollPosition::default(), bevy::ui::RelativeCursorPosition::default(), super::anim::HlScroll));
        // Only flames you can travel to (discovered); the rest show on the map, greyed.
        let mut rows: Vec<(String, String, bool)> = points.0.iter().filter(|p| p.world_name == st.world && discovery.is_discovered(&p.name)).map(|p| (point_name(&ui, &p.name), p.name.clone(), true)).collect();
        if rows.is_empty() {
            rows.push(("No Floo Flames found here yet".into(), String::new(), false));
        }
        rows.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        let bsize = desired_size(&ui, FT_BUTTON).max(Vec2::new(400.0, 60.0));
        for (label, name, found) in rows {
            let node = Node { width: px(bsize.x * scale), height: px(bsize.y * scale), flex_shrink: 0.0, ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, FT_BUTTON, Some(list), Some(node), scale, sf) else { continue };
            if let Some(t) = b.get("TheText") {
                // HL's list code pads the label past the fireplace emblem.
                let m = px(64.0 * scale);
                commands.entity(t).entry::<Node>().and_modify(move |mut n| n.margin.left = m);
                set_text(&mut commands, t, if found || name.is_empty() { label } else { format!("{label} ({})", ui.loc("Undiscovered").unwrap_or("Undiscovered")) });
                if !found {
                    super::build::set_tint(&mut commands, t, Color::srgb(0.55, 0.55, 0.55));
                }
            }
            if let Some(btn) = b.get("TheButton").filter(|_| !name.is_empty()) {
                commands.entity(btn).insert(MAct::Point(name.clone()));
            }
            if st.selected.as_deref() == Some(name.as_str())
                && let Some(t) = b.get("TheText")
            {
                super::build::set_tint(&mut commands, t, theme.gold);
            }
        }
        commands.spawn((Node { height: px(80.0 * scale), flex_shrink: 0.0, ..default() }, ChildOf(list)));
    }

    // HL's region popup (`RegionInfoPopup`): the region's name and its enemy level range, which
    // is our band (docs/design/progression.md §6.1) derived from HL's own range for the region.
    if let Some(pop) = inst.get("RegionInfoPopup") {
        // Below the Hogwarts / Hogsmeade tabs (its paper banner ran behind the Hogwarts tab, ui-10).
        // ui-11/13: still at tab height. The builder applies HL's slot padding (top 110) as this
        // node's margin, so setting the margin replaces it (60 moved it up, not down). The tab
        // banners end near y 150 in design units: 180 clears them.
        let top = px(180.0 * scale);
        let parent = commands.entity(pop).id();
        commands.queue(move |w: &mut World| {
            if let Some(mut n) = w.get_mut::<Node>(parent) {
                n.margin.top = top;
            }
        });
        let region = st.sel_region.as_ref().and_then(|k| data.regions.iter().find(|r| &r.key == k));
        set_shown(&mut commands, pop, region.is_some());
        set_opacity(&mut commands, pop, 1.0);
        if let Some(r) = region {
            let g = |n: &str| inst.get(&format!("RegionInfoPopup/{n}"));
            if let Some(e) = g("RegionInfo") {
                set_shown(&mut commands, e, true);
                set_opacity(&mut commands, e, 1.0);
            }
            let (band, (lo, hi)) = super::mapdata::band_of(r.hl_min, r.hl_max);
            for (n, t) in [("HeaderText", ui.loc(&r.loc_key).map(str::to_owned).unwrap_or_else(|| region_name(&ui, &r.key)).to_uppercase()), ("EnemyLevel", format!("{}  (Band T{band})", ui.loc("EnemyLevel").unwrap_or("Enemy Level"))), ("MinLevel", lo.to_string()), ("DividerText", "-".into()), ("MaxLevel", hi.to_string())] {
                if let Some(e) = g(n) {
                    set_text(&mut commands, e, t);
                }
            }
            // U03: HL's completion row (`UI_BP_RegionInfoItem`): the region's Floo Flames found /
            // total (the other HL rows count single-player collectibles we don't track per region).
            let o = origin;
            let in_region: Vec<&crate::floo::data::FlooPoint> = points.0.iter().filter(|p| data.region_at(bevy_to_ue(p.pos, o)).is_some_and(|x| x.key == r.key)).collect();
            let found = in_region.iter().filter(|p| discovery.is_discovered(&p.name)).count();
            if let Some(e) = g("ItemsContainer") {
                set_shown(&mut commands, e, !in_region.is_empty());
            }
            let item = |n: &str| inst.get(&format!("RegionInfoPopup/UI_BP_RegionInfoItem/{n}"));
            for (n, t) in [("ItemtypeText", ui.loc("FastTravel").unwrap_or("Floo Flames").to_owned()), ("CompletedText1", found.to_string()), ("DividerText1", "/".into()), ("TotalText1", in_region.len().to_string())] {
                if let Some(e) = item(n) {
                    set_text(&mut commands, e, t);
                }
            }
            if let (Some(e), Some((img, _))) = (item("Icon"), ui.image(ICON_FLOO)) {
                super::build::set_image(&mut commands, e, img);
            }
        }
    }

    // HL's map tooltip for the selection: name, description, travel hint.
    if let Some(tip) = inst.get("mapToolTip") {
        // HL moves the tooltip beside the hovered icon from code; ours sits bottom-right.
        let m = px(60.0 * scale);
        commands.entity(tip).entry::<Node>().and_modify(move |mut n| {
            n.justify_self = JustifySelf::End;
            n.margin.right = m;
        });
        let sel = st.selected.clone();
        let sel_icon = st.sel_icon.and_then(|i| data.icons.get(i)).filter(|_| sel.is_none());
        let sel_quest = st.sel_quest.and_then(|i| st.quests.get(i)).filter(|_| sel.is_none() && sel_icon.is_none()).cloned();
        set_shown(&mut commands, tip, sel.is_some() || sel_icon.is_some() || sel_quest.is_some());
        if let Some(q) = sel_quest {
            let g = |n: &str| inst.get(&format!("mapToolTip/{n}"));
            if let Some(e) = g("namePanel") {
                set_shown(&mut commands, e, true);
            }
            if let Some(e) = g("tooltipTitle") {
                set_text(&mut commands, e, q.title.clone());
            }
            if let Some(e) = g("tooltipDesc") {
                set_text(&mut commands, e, q.desc.clone());
            }
            for hide in ["mapIcon_1", "taskList", "ItemDivider", "ItemList", "missionAvailable", "requirementList", "MissionRewards", "ContextActionBox"] {
                if let Some(e) = g(hide) {
                    set_shown(&mut commands, e, false);
                }
            }
            if let (Some(e), Some((i, _))) = (g("mapIcon"), ui.image(q.icon)) {
                super::build::set_image(&mut commands, e, i);
            }
        }
        set_opacity(&mut commands, tip, 1.0);
        if let Some(ic) = sel_icon {
            let g = |n: &str| inst.get(&format!("mapToolTip/{n}"));
            if let Some(e) = g("namePanel") {
                set_shown(&mut commands, e, true);
            }
            if let Some(e) = g("tooltipTitle") {
                set_text(&mut commands, e, icon_name(&ui, &ic.key));
            }
            if let Some(e) = g("tooltipDesc") {
                let kind = ic.kind.map_or_else(|| if ic.beacon.starts_with("VENDOR") { "Shop".to_owned() } else { "Hogsmeade".to_owned() }, |k| k.label().to_owned());
                set_text(&mut commands, e, ui.loc(&format!("{}_desc", ic.key)).map(str::to_owned).unwrap_or(kind));
            }
            for hide in ["mapIcon_1", "taskList", "ItemDivider", "ItemList", "missionAvailable", "requirementList", "MissionRewards", "ContextActionBox"] {
                if let Some(e) = g(hide) {
                    set_shown(&mut commands, e, false);
                }
            }
            if let (Some(e), Some((i, _))) = (g("mapIcon"), ui.image(&ic.icon)) {
                super::build::set_image(&mut commands, e, i);
            }
        }
        if let Some(name) = sel {
            let g = |n: &str| inst.get(&format!("mapToolTip/{n}"));
            if let Some(e) = g("namePanel") {
                set_shown(&mut commands, e, true);
            }
            if let Some(e) = g("tooltipTitle") {
                set_text(&mut commands, e, point_name(&ui, &name));
            }
            let found = discovery.is_discovered(&name);
            let desc = ui.loc(&format!("{name}_desc")).map(str::to_owned).unwrap_or_default();
            let hint = if found { "Click again to travel by Floo Flame" } else { "Not yet discovered: visit it to travel here" };
            if let Some(e) = g("tooltipDesc") {
                set_text(&mut commands, e, if desc.is_empty() { hint.to_owned() } else { format!("{desc}\n\n{hint}") });
            }
            for hide in ["mapIcon_1", "taskList", "ItemDivider", "ItemList", "missionAvailable", "requirementList", "MissionRewards", "ContextActionBox"] {
                if let Some(e) = g(hide) {
                    set_shown(&mut commands, e, false);
                }
            }
            if let (Some(e), Some((i, _))) = (g("mapIcon"), ui.image(if found { ICON_FLOO } else { ICON_FLOO_OFF })) {
                super::build::set_image(&mut commands, e, i);
            }
        }
    }
}

impl HlMapUi {
    /// uipreview / bot hooks (no input synthesis): open a region's popup, select an icon by its
    /// DB key, toggle a filter category.
    pub fn preview_region(&mut self, key: &str) {
        self.sel_region = Some(key.to_owned());
    }
    pub fn preview_icon(&mut self, key: &str) {
        self.pending_icon = Some(key.to_owned());
    }
    pub fn toggle_filter(&mut self, k: IconKind) {
        let f = self.filters.get_or_insert_with(default_filters);
        if !f.remove(&k) {
            f.insert(k);
        }
    }
    /// Focuses a world tab (`Overland`, `Hogwarts`, `Hogsmeade`), as HL's map buttons do.
    pub fn show_world(&mut self, w: &str) {
        self.world = w.to_owned();
        self.selected = None;
        self.sel_icon = None;
        self.sel_region = None;
        self.centred = false;
        let (c, z) = match w {
            "Hogwarts" => (ue_to_map(Vec2::new(357000.0, -450000.0)), 6.0),
            "Hogsmeade" => (ue_to_map(Vec2::new(390000.0, -515500.0)), 6.0),
            _ => (Vec2::splat(0.5), 1.0),
        };
        self.center = c;
        self.zoom = z;
    }
}

pub(crate) fn origin(ws: &Option<Res<crate::world::stream::WorldStream>>) -> [f32; 3] {
    ws.as_ref().and_then(|w| w.world.origin_ue_cm.as_deref().and_then(|o| o.try_into().ok())).unwrap_or([354430.0, -443246.0, -83000.0])
}

/// Bevy world position → UE (x, y) cm (inverse of `floo::data`'s conversion).
pub fn bevy_to_ue(p: Vec3, origin: [f32; 3]) -> Vec2 {
    Vec2::new(p.x * 100.0 + origin[0], p.z * 100.0 + origin[1])
}

#[allow(clippy::too_many_arguments)]
fn clicks(
    q: Query<(&Interaction, &MAct), Changed<Interaction>>,
    mut st: ResMut<HlMapUi>,
    discovery: Option<Res<Discovery>>,
    points: Option<Res<FlooPoints>>,
    inv: Option<Res<crate::inventory::PlayerInventory>>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    mut state: Option<ResMut<MapState>>,
    mut travel: MessageWriter<FlooTravelRequest>,
    mut sfx: Option<ResMut<Messages<crate::sfx::SfxEvent>>>,
) {
    for (i, act) in &q {
        if *i != Interaction::Pressed {
            continue;
        }
        match act {
            MAct::World(w) => {
                let w = if st.world == *w { "Overland" } else { w };
                st.show_world(w);
                map_sound(&mut sfx, "UI_Map_Location_Enter");
            }
            MAct::Point(name) => {
                let found = discovery.as_ref().is_some_and(|d| d.is_discovered(name));
                if st.selected.as_deref() == Some(name.as_str()) && found {
                    // Owner's ask: "Travel disabled with a clear reason" — checked here too (not
                    // just the tooltip text), so a blocked trip never even sends the request; the
                    // tooltip (`update_gating`) is already showing why.
                    let blocked = points.as_ref().zip(discovery.as_ref()).and_then(|(points, discovery)| {
                        let point = points.0.iter().find(|p| &p.name == name)?;
                        let feet = local.single().ok()?.translation() - Vec3::Y * FLOAT_HEIGHT;
                        travel_reason(feet, points, &discovery.points, powder_count(inv.as_deref()), point)
                    });
                    if blocked.is_none() {
                        travel.write(FlooTravelRequest(name.clone()));
                        st.selected = None;
                        if let Some(s) = state.as_mut() {
                            s.open = false;
                        }
                    }
                } else {
                    st.selected = Some(name.clone());
                    st.sel_icon = None;
                    map_sound(&mut sfx, "UI_Map_Highlight");
                }
            }
            MAct::Region(k) => {
                st.sel_region = if st.sel_region.as_ref() == Some(k) { None } else { Some(k.clone()) };
                map_sound(&mut sfx, "UI_Map_Highlight");
            }
            MAct::Quest(i) => {
                st.sel_quest = if st.sel_quest == Some(*i) { None } else { Some(*i) };
                st.sel_icon = None;
                st.selected = None;
                map_sound(&mut sfx, "UI_Map_Highlight");
            }
            MAct::Icon(i) => {
                st.sel_icon = if st.sel_icon == Some(*i) { None } else { Some(*i) };
                st.sel_quest = None;
                st.selected = None;
                map_sound(&mut sfx, "UI_Map_Highlight");
            }
            MAct::Filter(k) => {
                st.toggle_filter(*k);
                map_sound(&mut sfx, "UI_Map_Highlight");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn pan_zoom(
    keys: Res<ButtonInput<KeyCode>>,
    mut st: ResMut<HlMapUi>,
    mut m3: ResMut<Map3d>,
    scroll: Res<AccumulatedMouseScroll>,
    mouse: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    time: Res<Time<Real>>,
    win: Query<&Window, With<PrimaryWindow>>,
    hovered: Query<&Interaction>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    points: Option<Res<FlooPoints>>,
    mut sfx: Option<ResMut<Messages<crate::sfx::SfxEvent>>>,
    mut last_zoom_sound: Local<f32>,
) {
    if st.root.is_none() {
        return;
    }
    if keys.just_pressed(LIST_KEY) {
        st.list_open = !st.list_open;
    }
    let (wsize, _) = window(&win);
    let dt = time.delta_secs().min(0.1);
    let over_ui = hovered.iter().any(|i| *i != Interaction::None);
    for b in [MouseButton::Left, MouseButton::Right] {
        if mouse.just_pressed(b) && !over_ui && st.dragging.is_none() {
            st.dragging = Some(b);
        }
    }
    if st.dragging.is_some_and(|b| !mouse.pressed(b)) {
        st.dragging = None;
    }
    // The wheel over a list (the Floo list scrolls) doesn't zoom the map.
    let lines = if over_ui && st.list_open {
        0.0
    } else {
        match scroll.unit {
            MouseScrollUnit::Line => scroll.delta.y,
            MouseScrollUnit::Pixel => scroll.delta.y / 40.0,
        }
    };
    let cursor = win.single().ok().and_then(|w| w.cursor_position()).unwrap_or(wsize / 2.0);
    let scene = scene_of(&st);

    if let Some(s) = m3.want.filter(|s| *s == scene) {
        let p = m3.params(s);
        // Open on the player (or the tab's own points), at HL's default framing.
        if !st.centred || m3.view_scene() != Some(s) {
            let o = origin(&ws);
            let inside = |p: Vec2| m3.bounds(s).is_some_and(|(a, b)| p.cmpge(a.xz()).all() && p.cmple(b.xz()).all());
            let focus = local.single().ok().map(|me| world_to_stage(&m3, s, bevy_to_ue(me.translation(), o)).xz()).filter(|p| inside(*p))
            .or_else(|| {
                let pts: Vec<Vec2> = points.as_ref()?.0.iter().filter(|q| q.world_name == st.world).map(|q| world_to_stage(&m3, s, bevy_to_ue(q.pos, o)).xz()).collect();
                (!pts.is_empty()).then(|| pts.iter().sum::<Vec2>() / pts.len() as f32)
            })
            .unwrap_or_else(|| m3.bounds(s).map_or(Vec2::ZERO, |(a, b)| ((a + b) * 0.5).xz()));
            m3.reset_view(s, focus);
            st.centred = true;
        }
        match st.dragging {
            Some(MouseButton::Left) if motion.delta != Vec2::ZERO => {
                // The ground under the cursor stays under the cursor (HL's drag), capped by HL's
                // drag speed factor.
                let before = m3.unproject(s, cursor - motion.delta, wsize);
                let after = m3.unproject(s, cursor, wsize);
                if let (Some(a), Some(b)) = (before, after) {
                    let mut d = (a - b).xz();
                    let max = m3.view.radius * 0.01 * p.drag_max_speed * dt.max(1.0 / 240.0) * 10.0;
                    if d.length() > max {
                        d = d.normalize() * max;
                    }
                    m3.view.focus += d;
                    m3.view.vel = d / dt.max(1e-3);
                }
            }
            Some(MouseButton::Right) if motion.delta.x != 0.0 => {
                m3.view.yaw = (m3.view.yaw + motion.delta.x * 0.25).clamp(p.yaw_limit.x, p.yaw_limit.y);
            }
            Some(_) => m3.view.vel = Vec2::ZERO,
            None => {
                // Flick: keep gliding, decaying by HL's deceleration factor.
                let v = m3.view.vel;
                m3.view.focus += v * dt;
                m3.view.vel = v * (-p.flick_decel * dt).exp();
                if m3.view.vel.length() < 0.05 {
                    m3.view.vel = Vec2::ZERO;
                }
            }
        }
        if lines != 0.0 && !over_ui {
            let now = time.elapsed_secs();
            if now - *last_zoom_sound > 0.2 {
                *last_zoom_sound = now;
                map_sound(&mut sfx, if lines > 0.0 { "UI_Map_Zoom_In_Pressed" } else { "UI_Map_Zoom_Out_Pressed" });
            }
            m3.view.target_radius = (m3.view.target_radius * (1.0 - lines * 0.12)).clamp(p.radius_limit.x, p.radius_limit.y);
        }
        // Ease toward the wheel's target radius (HL's radius speed is a rate, not a jump).
        let r = m3.view.radius;
        m3.view.radius = r + (m3.view.target_radius - r) * (1.0 - (-12.0 * dt).exp());
        if let Some((lo, hi)) = m3.bounds(s) {
            m3.view.focus = m3.view.focus.clamp(lo.xz(), hi.xz());
        }
        return;
    }

    // 2D fallback art.
    let side = wsize.y * st.zoom.max(0.1);
    if st.dragging == Some(MouseButton::Left) && motion.delta != Vec2::ZERO {
        st.center -= motion.delta / side;
    }
    if lines != 0.0 {
        let before = st.center + (cursor - wsize / 2.0) / side;
        st.zoom = (st.zoom * (1.0 + lines * 0.15)).clamp(0.8, 12.0);
        let side2 = wsize.y * st.zoom;
        st.center = before - (cursor - wsize / 2.0) / side2;
    }
    st.center = st.center.clamp(Vec2::ZERO, Vec2::ONE);
}

#[allow(clippy::too_many_arguments)]
fn place(
    mut commands: Commands,
    mut st: ResMut<HlMapUi>,
    ui: Res<HlUi>,
    mut m3: ResMut<Map3d>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut nodes: Query<&mut Node>,
    mut xforms: Query<&mut UiTransform>,
    mut art_img: Query<&mut ImageNode>,
    pins: Query<(Entity, &MapPin, Option<&MapLabel>)>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    // Remote avatars include NPCs and creatures: only players get HL's other-player icon (ui-10).
    others: Query<(&GlobalTransform, &crate::net::avatar::RemoteAvatar)>,
    nonplayers: Query<(), Or<(With<shared::net::Npc>, With<shared::enemy::Creature>)>>,
    cam: Query<&crate::camera::OrbitCam>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
) {
    let (Some(art), Some(icons)) = (st.art, st.icons) else { return };
    let (wsize, _) = window(&win);
    let o = origin(&ws);
    // HL fades the map in as it opens.
    let fade = (st.opened / 0.25).clamp(0.0, 1.0);
    if let Ok(mut img) = art_img.get_mut(art) {
        let a = fade;
        if (img.color.alpha() - a).abs() > 0.01 {
            img.color.set_alpha(a);
        }
    }
    let scene = scene_of(&st);
    let three_d = st.art_is_3d && m3.want == Some(scene);
    let (zoom, center) = (st.zoom, st.center);
    // Where a world point lands on screen (window logical px).
    let screen = |ue: Vec2| -> Option<Vec2> {
        if three_d {
            m3.project(scene, world_to_stage(&m3, scene, ue), wsize)
        } else {
            let side = wsize.y * zoom;
            let tl = wsize / 2.0 - center * side;
            Some(tl + ue_to_map(ue) * side)
        }
    };
    // The art node.
    if let Ok(mut n) = nodes.get_mut(art) {
        let (l, t, w, h) = if three_d {
            (px(0.0), px(0.0), px(wsize.x), px(wsize.y))
        } else {
            let side = wsize.y * st.zoom;
            let tl = wsize / 2.0 - st.center * side;
            (px(tl.x), px(tl.y), px(side), px(side))
        };
        if n.left != l || n.top != t || n.width != w || n.height != h {
            n.left = l;
            n.top = t;
            n.width = w;
            n.height = h;
        }
    }
    let put = |e: Entity, at: Option<Vec2>, nodes: &mut Query<&mut Node>| {
        let Ok(mut n) = nodes.get_mut(e) else { return };
        let on = at.filter(|p| p.x > -50.0 && p.y > -50.0 && p.x < wsize.x + 50.0 && p.y < wsize.y + 50.0);
        match on {
            Some(p) => {
                n.left = px(p.x);
                n.top = px(p.y);
                if n.display != Display::Flex {
                    n.display = Display::Flex;
                }
            }
            None if n.display != Display::None => n.display = Display::None,
            None => {}
        }
    };
    let mut labels: Vec<(Entity, Vec2, usize)> = vec![];
    // Icons on screen: names keep clear of them (ui-13: the castle wing names ran across Floo
    // seals, which read as names overlapping each other).
    let mut icons_at: Vec<Vec2> = vec![];
    for (e, pin, label) in &pins {
        match (label, screen(pin.0)) {
            (Some(l), Some(p)) => labels.push((e, p, l.chars)),
            _ => {
                let at = screen(pin.0);
                if let Some(p) = at {
                    icons_at.push(p);
                }
                put(e, at, &mut nodes);
            }
        }
    }
    labels.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    let placed = place_labels(&labels.iter().map(|l| (l.1, l.2)).collect::<Vec<_>>(), &icons_at, st.built_scale);
    for ((e, ..), p) in labels.iter().zip(placed) {
        put(*e, Some(p), &mut nodes);
    }
    let facing = cam.iter().next().map_or(0.0, |c| c.yaw);
    // HL's 3D player arrow stands on the papercraft scene at the player (map3d draws it); the
    // 2D blip is only for the flat fallback art or a scene without the arrow.
    let arrow = three_d && m3.has_arrow(scene);
    let pose = local.single().ok().filter(|_| arrow).map(|gt| (world_to_stage(&m3, scene, bevy_to_ue(gt.translation(), o)).xz(), Vec2::new(-facing.sin(), -facing.cos())));
    if let (Some(p), Ok(gt)) = (st.player, local.single()) {
        // HL's 2D blip also over the 3D scene: while the scene draws as bare paper (RC22's flat
        // tan map) its 3D arrow is invisible, and the player could not find themselves.
        put(p, screen(bevy_to_ue(gt.translation(), o)), &mut nodes);
        // HL's blip points where the player faces (camera yaw: 0 = facing -Z = north).
        let yaw = facing - if three_d { (m3.view.yaw - 90.0).to_radians() } else { 0.0 };
        // Main-thread pass: change-only (a `UiTransform` write re-lays out the whole UI).
        if let Ok(mut t) = xforms.get_mut(p)
            && t.rotation != Rot2::radians(-yaw)
        {
            t.rotation = Rot2::radians(-yaw);
        }
    }
    // Other players: HL's other-player icon, one per remote avatar.
    let players: Vec<&GlobalTransform> = others.iter().filter(|(_, a)| !nonplayers.contains(a.data)).map(|(g, _)| g).collect();
    let n_others = players.len();
    while st.others.len() < n_others {
        let e = spawn_icon(&mut commands, &ui, icons, &[(ICON_OTHER, Color::WHITE)], 30.0 * st.built_scale, 5, ());
        st.others.push(e);
    }
    while st.others.len() > n_others {
        if let Some(e) = st.others.pop() {
            commands.entity(e).despawn();
        }
    }
    for (e, gt) in st.others.clone().into_iter().zip(players.iter().copied()) {
        put(e, screen(bevy_to_ue(gt.translation(), o)), &mut nodes);
    }
    if m3.arrow != pose {
        m3.arrow = pose;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names keep off icons and each other (ui-13: wing names across Floo seals).
    #[test]
    fn labels_avoid_icons_and_each_other() {
        let labels = [(Vec2::new(500.0, 300.0), 16), (Vec2::new(520.0, 310.0), 14)];
        let icons = [Vec2::new(500.0, 300.0)];
        let p = place_labels(&labels, &icons, 1.0);
        let w = |c: usize| c as f32 * 15.0 + 16.0;
        for (i, q) in p.iter().enumerate() {
            let hw = w(labels[i].1) * 0.5;
            assert!((q.x - icons[0].x).abs() >= hw + 22.0 || (q.y - icons[0].y).abs() >= 39.0, "label {i} on the icon: {q}");
        }
        assert!((p[0].y - p[1].y).abs() >= 34.0 || (p[0].x - p[1].x).abs() >= (w(16) + w(14)) * 0.5);
    }

    /// Owner's playtest: the map opens on the tab whose flames are around the player.
    #[test]
    fn map_opens_on_the_players_tab() {
        let pt = |name: &str, world: &str, x: f32| crate::floo::data::FlooPoint { name: name.into(), world_name: world.into(), pos: Vec3::new(x, 0.0, 0.0), yaw: 0.0, is_floo: false };
        let points = vec![pt("FT_HW_GreatHall", "Hogwarts", 0.0), pt("FT_HM_Village", "Hogsmeade", 900.0), pt("FT_OL_Hamlet", "Overland", 3000.0)];
        assert_eq!(world_tab(&points, Vec3::new(20.0, 0.0, 0.0)), "Hogwarts");
        assert_eq!(world_tab(&points, Vec3::new(880.0, 0.0, 0.0)), "Hogsmeade");
        assert_eq!(world_tab(&points, Vec3::new(3010.0, 0.0, 0.0)), "Overland");
        assert_eq!(world_tab(&points, Vec3::new(-5000.0, 0.0, 0.0)), "Overland", "far from every flame");
        assert_eq!(world_tab(&[], Vec3::ZERO), "Overland");
    }

    /// The screen's systems initialise together (no conflicting queries) and the calibration
    /// round-trips.
    #[test]
    fn systems_initialise() {
        assert_eq!(readable_key("HM_ThreeBroomsticks"), "Three Broomsticks");
        assert_eq!(readable_key("HM_DogweednDeathcap"), "Dogweedn Deathcap");
        assert_eq!(readable_key("BC_LRG_Chepstow_X=247268"), "Chepstow");
        let mut world = World::new();
        world.init_resource::<MapData>();
        let mut s = Schedule::default();
        s.add_systems((build, refresh, update_gating, clicks, pan_zoom, place).chain());
        s.initialize(&mut world).unwrap();
        let ue = Vec2::new(380244.0, -323580.0);
        let c = cal(MapScene::Overland);
        let back = stage_to_world(MapScene::Overland, (ue * c.scale + c.offset) * 0.01);
        assert!((back - ue).length() < 1.0);
    }
}
