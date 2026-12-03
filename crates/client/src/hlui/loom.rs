//! Economy Stage F (docs/design/economy.md §5.1, §5.3, §8): the **Enchanted Loom** on HL's own
//! `UI_BP_Loom` (gear grid, `UI_BP_LoomUpgradePanel` with `UI_BP_GearUpgrades` markers and the
//! `UI_BP_Loom_IngredientsList`), and the net side of craft skills, the Loom and house projects,
//! shared by windowed players and headless bots.
//!
//! - **Net** ([`LoomNetPlugin`], also headless): sends the [`CraftsRequest`]s queued by chat lines
//!   and bot steps ([`command`]: `/loom ...`, `/craft ...`, `/project ...`), keeps the server's last
//!   [`CraftsSync`] ([`CraftsView`]) and logs each one (the bot harness reads it).
//! - **Screen** (windowed, opened by `/loom` where the Loom works: the Room of Requirement, or Gladrags while
//!   the Room is closed; elsewhere one chat line says where it is): click a piece; `Tab` switches offence /
//!   defence, `Enter` weaves the next level, `Esc` closes. Refusals show in the upgrade panel's footer.

use std::sync::Mutex;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::{
    crafts::{CraftsRequest, CraftsSync, GearRef, GearStat, LoomPiece},
    net::ReliableChannel,
};

use super::HlUi;
use super::build::{HlInstance, desired_size, set_image, set_shown, set_text, set_tint, spawn_widget};
use super::vendor::{ICON_BUTTON, LEGEND_ITEM, bind_icon};
use crate::camera::InputBlocked;
use crate::net::NetClient;
use crate::ui_theme::UiTheme;

pub const LOOM: &str = "UI_BP_Loom";
const STRIDE: usize = 4;
/// Between the pieces' tiles (design px).
const GAP: f32 = 8.0;
const WIDGETS: [&str; 3] = [LOOM, ICON_BUTTON, LEGEND_ITEM];

static OUT: Mutex<Vec<CraftsRequest>> = Mutex::new(Vec::new());

/// Queues a `/loom ...`, `/craft ...` or `/project ...` line; `false` if it is none of them.
pub fn command(line: &str) -> bool {
    match shared::crafts::parse_command(line) {
        Some(r) => {
            OUT.lock().unwrap_or_else(|e| e.into_inner()).push(r);
            true
        }
        None => false,
    }
}

fn push(r: CraftsRequest) {
    OUT.lock().unwrap_or_else(|e| e.into_inner()).push(r);
}

/// Skills, the Loom and the house project as the server last described them.
#[derive(Resource, Default)]
pub struct CraftsView {
    pub sync: Option<CraftsSync>,
    /// Real seconds when `sync` arrived.
    pub at: f32,
    /// The Loom screen is open.
    pub open: bool,
}

pub struct LoomNetPlugin;

impl Plugin for LoomNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CraftsView>().add_systems(Update, net_io.in_set(crate::net::NetSet));
    }
}

// RC58 econ-netfix (see `trade::net_io`): sender and receiver are separate queries; the receiver
// only exists once the server's first `CraftsSync` has arrived.
pub(crate) fn net_io(
    time: Res<Time<Real>>,
    mut view: ResMut<CraftsView>,
    mut client: Query<&mut MessageSender<CraftsRequest>, (With<NetClient>, With<Connected>)>,
    mut rx: Query<&mut MessageReceiver<CraftsSync>, With<NetClient>>,
) {
    for s in rx.iter_mut().flat_map(|mut rx| rx.receive().collect::<Vec<_>>()) {
        info!("crafts: {}{}", if s.ok { "" } else { "refused: " }, s.text);
        for k in &s.skills {
            info!("crafts:   {} {}/{}{}", k.craft.name(), k.points, k.cap, if k.mastered { " (master)" } else { "" });
        }
        for p in s.loom.iter().flatten() {
            info!("crafts:   loom {:?} {} off {} def {} trait {:?} bound {}", p.gear, p.id, p.off, p.def, p.trait_id, p.bound);
        }
        if let Some(p) = &s.project {
            info!("crafts:   project {} ({}): {:?}{} mine {} hp {}/{}", p.title, p.term, p.needs, if p.done { " DONE" } else { "" }, p.mine, p.hp_week, p.hp_week_cap);
        }
        view.sync = Some(s);
        view.at = time.elapsed_secs();
    }
    // Not connected yet: requests stay queued in `OUT` until the link is up.
    let Ok(mut tx) = client.single_mut() else { return };
    for r in std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner())) {
        if r == CraftsRequest::OpenLoom {
            view.open = true;
        }
        info!("crafts: sending {r:?}");
        tx.send::<ReliableChannel>(r);
    }
}

// ---------------------------------------------------------------------------
// The screen (windowed)
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub struct HlLoomUi {
    /// The picked piece.
    pub selected: Option<GearRef>,
    pub stat: Option<GearStat>,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    error_shown_at: f32,
    /// The piece and stat a refusal on show answered: picking another clears it.
    refused_on: Option<(Option<GearRef>, Option<GearStat>)>,
}

#[derive(Component)]
struct LoomRoot;

#[derive(Component, Clone, Debug)]
struct Pick(GearRef);

pub fn register(app: &mut App) {
    app.init_resource::<HlLoomUi>().init_resource::<CraftsView>().add_systems(Update, (gate, keys, build, refresh, clicks, error_box, chat_reply).chain().in_set(crate::net::NetSet));
}

/// The shopkeeper who keeps the Loom while the Room of Requirement is closed (`server::economy::loom::SHOP`).
const SHOP: &str = "AugustusHill";
/// How near his shop counts as at Gladrags (`server::quests::commissions::CLOSED_SHOP_M`).
const SHOP_M: f32 = 25.0;

/// Where the Loom works, as the server's `economy::loom::place` decides with its default tuning: the Room of
/// Requirement, or Gladrags while the Room is closed. `None` here; else the line saying where it is.
fn away_from_loom(room_open: bool, in_room: bool, at_shop: bool) -> Option<&'static str> {
    if in_room || (!room_open && at_shop) {
        None
    } else if room_open {
        Some("The Enchanted Loom is in the Room of Requirement")
    } else {
        Some("The Enchanted Loom is at Gladrags Wizardwear in Hogsmeade")
    }
}

/// `/loom` away from the Loom: no screen, one chat line saying where it is (the server would refuse every job).
#[allow(clippy::too_many_arguments)]
fn gate(
    mut view: ResMut<CraftsView>,
    mut was_open: Local<bool>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    me: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    npcs: Query<(&GlobalTransform, &shared::net::Npc)>,
    counters: Query<(&GlobalTransform, &super::vendor::ShopCounter)>,
    chat: Option<ResMut<super::chat::HlChat>>,
    time: Res<Time<Real>>,
) {
    let opened = view.open && !*was_open;
    *was_open = view.open;
    if !opened {
        return;
    }
    let world = world.as_deref().cloned().unwrap_or_default();
    let in_room = matches!(&world, crate::dungeons::travel::CurrentWorld::Dungeon(k) if crate::dungeons::data::is_room_of_requirement(k));
    // No player in the world (`uipreview loom`): nowhere to be away from.
    let Ok(me) = me.single() else { return };
    let near = Some(me.translation()).and_then(|at| {
        let shop = npcs.iter().filter(|(_, n)| n.character == SHOP).map(|(t, _)| t.translation()).chain(counters.iter().filter(|(_, c)| c.id == SHOP).map(|(t, _)| t.translation()));
        shop.map(|p| p.distance(at)).min_by(f32::total_cmp)
    });
    let at_shop = super::vendor::vendor_dev_override() || (world == crate::dungeons::travel::CurrentWorld::Overland && near.is_some_and(|d| d <= SHOP_M));
    let Some(line) = away_from_loom(shared::ror::enabled(), in_room, at_shop) else { return };
    info!("loom: not at the Loom ({world:?}, Gladrags {near:?} m): {line}");
    view.open = false;
    *was_open = false;
    if let Some(mut chat) = chat {
        chat.system_line(line.to_owned(), time.elapsed_secs());
    }
}

/// The server's words with item ids as the game names them (`Jobberknoll_Byproduct` -> "Jobberknoll Feather"); a
/// token keeps its trailing `,` `:` `.` `;`. Only id-shaped tokens (a capital first, or a `_`): HL's item table
/// has a "level" too, and "offence level 1" read "offence Level 1".
pub(crate) fn readable(text: &str, name: impl Fn(&str) -> Option<String>) -> String {
    let id_like = |w: &str| w.contains('_') || w.starts_with(|c: char| c.is_ascii_uppercase());
    text.split(' ')
        .map(|w| {
            let core = w.trim_end_matches([',', ':', '.', ';']);
            match name(core).filter(|_| id_like(core)) {
                Some(n) => format!("{n}{}", &w[core.len()..]),
                _ => w.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An item id's name for [`readable`]: HL's, else the inventory's label for an id-looking word.
fn item_word(ui: &HlUi, id: &str) -> Option<String> {
    ui.item_name(id).map(str::to_owned).or_else(|| id.contains('_').then(|| crate::inventory::display_label(id)))
}

/// A `/loom`, `/craft` or `/project` typed in chat with no screen open to answer it: the reply as a System line
/// (it went only to the log before, so an upgrade or a refusal looked like nothing happened).
fn chat_reply(view: Res<CraftsView>, project: Option<Res<super::project::HlProjectUi>>, ui: Res<HlUi>, chat: Option<ResMut<super::chat::HlChat>>, time: Res<Time<Real>>, mut seen: Local<f32>) {
    if view.at <= *seen {
        return;
    }
    *seen = view.at;
    let (Some(s), Some(mut chat)) = (view.sync.as_ref(), chat) else { return };
    if s.text.is_empty() || view.open || project.is_some_and(|p| p.open) {
        return;
    }
    let text = readable(&s.text, |id| item_word(&ui, id));
    let mut c = text.chars();
    let text = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    chat.system_line(text, time.elapsed_secs());
}

fn piece<'a>(view: &'a CraftsView, r: &GearRef) -> Option<&'a LoomPiece> {
    view.sync.as_ref()?.loom.as_ref()?.iter().find(|p| p.gear == *r)
}

/// RC60: opening the Loom closes a letter being written (RC59 gate: the Loom opened on top of the
/// letter window and both stayed up). `OPENHL_LOOM_CLOSES_LETTER=0` = they stack (RC59).
fn loom_closes_letter() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LOOM_CLOSES_LETTER").is_ok_and(|v| v.trim() == "0"))
}

#[allow(clippy::too_many_arguments)]
fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut view: ResMut<CraftsView>,
    mut ui: ResMut<HlLoomUi>,
    mut blocked: ResMut<InputBlocked>,
    mut was_open: Local<bool>,
    mut hl: ResMut<HlUi>,
    draft: Option<ResMut<super::trade::LetterDraft>>,
) {
    if view.open != *was_open {
        blocked.0 = view.open;
        *was_open = view.open;
        if view.open
            && loom_closes_letter()
            && let Some(mut d) = draft
            && d.to.is_some()
        {
            info!("loom: opened over a letter being written; the letter is closed");
            *d = super::trade::LetterDraft::default();
        }
    }
    if !view.open {
        return;
    }
    // The letter window's own close (a frame later, either order) clears the block: keep it while open.
    if loom_closes_letter() {
        blocked.0 = true;
    }
    for n in WIDGETS {
        hl.request(n);
    }
    if keys.just_pressed(KeyCode::Escape) {
        view.open = false;
        return;
    }
    if keys.just_pressed(KeyCode::Tab) {
        ui.stat = Some(if ui.stat == Some(GearStat::Defence) { GearStat::Offence } else { GearStat::Defence });
    }
    if keys.just_pressed(KeyCode::Enter)
        && let Some(r) = ui.selected.clone()
    {
        push(CraftsRequest::Upgrade { gear: r, stat: ui.stat.unwrap_or(GearStat::Offence) });
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, view: Res<CraftsView>, mut state: ResMut<HlLoomUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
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
    if state.inst.is_some() || !theme.settled() || WIDGETS.iter().any(|n| ui.ready(n).is_none()) || !super::build::keys_ready(&mut ui, &["Tab", "Enter", "Esc"]) {
        return;
    }
    let root = commands
        .spawn((LoomRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(500), Name::new("HL Loom screen")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, LOOM, Some(root), None, scale, phys) else { return };
    // The pieces and the upgrade panel side by side. HL's `showUpgradePanel` slides the pieces off screen and
    // fades them out (its pick-then-upgrade flow), so the panel is shown without it.
    if let Some(e) = inst.get("upgradePanel") {
        set_shown(&mut commands, e, true);
    }
    // No helper text: the title, the pieces, the panel. The panel's footer shows only a refusal (`error_box`).
    for hide in ["loomDescription", "comparePanel", "traitListBorder", "traitCostPanel", "loomDetails", "WarningBox", "upgradePanel/upgradeLegend", "upgradePanel/detailsLegendBar"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    // HL sizes the pieces' scroll box from code (the blueprint's slot is 100 x 30): four tiles across, as the
    // inventory's gear grid.
    if let Some(sb) = inst.get("gearScrollBox/UI_BP_SimpleScrollBox") {
        let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let (w, h) = ((cell.x * STRIDE as f32 + GAP * (STRIDE as f32 - 1.0) + 20.0) * scale, 650.0 * scale);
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
    if let Some(panel) = inst.get("ScreenLegend/ParentLegendPanel") {
        let entries: [(&[&str], &str); 3] = [(&["Tab"], "Offence / Defence"), (&["Enter"], "Upgrade"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
        for (keys, label) in entries {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
                super::build::bind_legend(&mut commands, &ui, &l, keys, label, scale);
            }
        }
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.built_scale = scale;
    state.key = 0;
    state.refused_on = None;
}

/// HL's colour for an ingredient count (`UI_BP_Loom_Ingredient`'s `HasIngredientsColor` / `NotEnoughColor`).
fn count_color(defaults: &serde_json::Value, enough: bool) -> Option<Color> {
    let c = defaults.get(if enough { "HasIngredientsColor" } else { "NotEnoughColor" })?.get("SpecifiedColor")?.as_array()?;
    let c: Vec<f32> = c.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect();
    (c.len() == 4).then(|| Color::linear_rgba(c[0], c[1], c[2], c[3]))
}

fn hash_of(h: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut s = std::collections::hash_map::DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

/// Where a nested `UI_BP_ItemScrollBox` takes its content.
fn content_of(inst: &HlInstance, base: &str) -> Option<Entity> {
    [format!("{base}/UI_BP_SimpleScrollBox/ScrollContent"), format!("{base}/UI_BP_SimpleScrollBox/InternalScrollBox"), base.to_owned()].iter().find_map(|n| inst.get(n))
}

#[allow(clippy::too_many_arguments)]
fn refresh(mut commands: Commands, view: Res<CraftsView>, mut state: ResMut<HlLoomUi>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let (scale, phys) = window_scale(&ui, &win);
    let pieces: Vec<LoomPiece> = view.sync.as_ref().and_then(|s| s.loom.clone()).unwrap_or_default();
    if state.selected.as_ref().is_none_or(|r| !pieces.iter().any(|p| p.gear == *r)) {
        state.selected = pieces.first().map(|p| p.gear.clone());
    }
    let stat = state.stat.unwrap_or(GearStat::Offence);
    let sel = state.selected.as_ref().and_then(|r| piece(&view, r)).cloned();
    let cost = sel.as_ref().and_then(|p| if stat == GearStat::Offence { p.next_off.clone() } else { p.next_def.clone() });
    let mut ids: Vec<&str> = pieces.iter().map(|p| p.id.as_str()).collect();
    if let Some(c) = &cost {
        ids.extend(c.items.iter().map(|i| i.0.as_str()));
    }
    ui.request_icons(ids.iter().copied());
    let icons = ids.iter().filter(|i| ui.item_icon(i).is_some()).count();
    let key = hash_of((&pieces, &state.selected, stat, &cost, icons, (scale * 100.0) as i32));
    if key == state.key {
        return;
    }
    state.key = key;
    let name = |id: &str| ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id));
    if let Some(e) = inst.get("screenTitle") {
        set_text(&mut commands, e, "Enchanted Loom");
    }
    // The pieces.
    if let Some(list) = content_of(&inst, "gearScrollBox") {
        commands.entity(list).despawn_children();
        let cell = desired_size(&ui, ICON_BUTTON).max(Vec2::splat(64.0));
        let gap = GAP;
        let grid = commands
            .spawn((
                Node {
                    display: Display::Grid,
                    grid_template_columns: vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)],
                    grid_auto_rows: vec![GridTrack::px(cell.y * scale)],
                    column_gap: px(gap * scale),
                    row_gap: px(gap * scale),
                    ..default()
                },
                ChildOf(list),
            ))
            .id();
        for (k, p) in pieces.iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((k / STRIDE + 1) as i16), grid_column: GridPlacement::start((k % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((_, b)) = spawn_widget(&mut commands, &ui, &theme, ICON_BUTTON, Some(grid), Some(node), scale, phys) else { continue };
            bind_icon(&mut commands, &ui, &theme, &b, &p.id, 1, state.selected.as_ref() == Some(&p.gear));
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(Pick(p.gear.clone()));
            }
        }
    }
    // The upgrade panel.
    let level = sel.as_ref().map_or(0, |p| if stat == GearStat::Offence { p.off } else { p.def });
    if let Some(e) = inst.get("upgradePanel/TitleText") {
        set_text(&mut commands, e, sel.as_ref().map(|p| name(&p.id)).unwrap_or_default());
    }
    if let Some(e) = inst.get("upgradePanel/upgradeStatTitle") {
        set_text(&mut commands, e, if stat == GearStat::Offence { "Offence" } else { "Defence" });
    }
    if let Some(e) = inst.get("upgradePanel/current_Value") {
        set_text(&mut commands, e, level.to_string());
    }
    if let Some(e) = inst.get("upgradePanel/upgradeValue") {
        set_text(&mut commands, e, if level < 3 { (level + 1).to_string() } else { String::new() });
    }
    for (n, k) in ["upgrade1", "upgrade2", "upgrade3"].iter().zip(1u8..) {
        if let Some(e) = inst.get(&format!("upgradePanel/gearUpgrades/{n}/upgradeFill")) {
            set_shown(&mut commands, e, level >= k);
        }
    }
    if let Some(e) = inst.get("upgradePanel/gearUpgrades/UpgradesText") {
        set_text(&mut commands, e, format!("{level}/3"));
    }
    if let Some(e) = inst.get("upgradePanel/fullyUpgradedMessage") {
        set_shown(&mut commands, e, sel.is_some() && cost.is_none());
    }
    if let Some(e) = inst.get("upgradePanel/requirementsTitle") {
        let gold = cost.as_ref().map_or(0, |c| c.gold);
        let master = cost.as_ref().is_some_and(|c| c.needs_master);
        set_text(&mut commands, e, if cost.is_none() { String::new() } else if master { format!("{gold} Galleons · Enchanting master") } else { format!("{gold} Galleons") });
    }
    let rows = cost.as_ref().map(|c| c.items.clone()).unwrap_or_default();
    for k in 0..7 {
        let base = format!("upgradePanel/upgradeList/ingredient{}", k + 1);
        let Some(row) = inst.get(&base) else { continue };
        let Some((id, need, have)) = rows.get(k) else {
            set_shown(&mut commands, row, false);
            continue;
        };
        set_shown(&mut commands, row, true);
        if let Some(e) = inst.get(&format!("{base}/IngredientName")) {
            set_text(&mut commands, e, name(id));
        }
        if let Some(e) = inst.get(&format!("{base}/inventoryCount")) {
            set_text(&mut commands, e, have.to_string());
            let defaults = inst.classes.iter().find(|(p, _)| *p == format!("{base}/")).map(|(_, bp)| &bp.defaults);
            let enough = have >= need;
            let short = if enough { None } else { Some(theme.error) };
            if let Some(c) = defaults.and_then(|d| count_color(d, enough)).or(short) {
                set_tint(&mut commands, e, c);
            }
        }
        if let Some(e) = inst.get(&format!("{base}/requiredCount")) {
            set_text(&mut commands, e, need.to_string());
        }
        if let (Some(e), Some(img)) = (inst.get(&format!("{base}/IngredientIconStub")), ui.item_icon(id)) {
            set_image(&mut commands, e, img);
        }
    }
}

fn clicks(q: Query<(&Interaction, &Pick), Changed<Interaction>>, mut state: ResMut<HlLoomUi>) {
    for (i, p) in &q {
        if *i == Interaction::Pressed {
            state.selected = Some(p.0.clone());
        }
    }
}

/// A refusal shows in the upgrade panel's footer, HL's place for "not enough ingredients"
/// (`upgradeLegend/missingIngredientsMessage`), until the next answer or another piece or stat. HL's screen-centre
/// `WarningBox` covered the ingredient rows, and its `ShowErrorMessage` fade is bound to a widget the blueprint no
/// longer has, so it never left.
fn error_box(mut commands: Commands, mut state: ResMut<HlLoomUi>, view: Res<CraftsView>, ui: Res<HlUi>) {
    let Some((_, inst)) = state.inst.clone() else { return };
    let on = (state.selected.clone(), state.stat);
    let mut show = None;
    if let Some(s) = view.sync.as_ref().filter(|_| view.at > state.error_shown_at) {
        state.error_shown_at = view.at;
        show = Some(!s.ok && !s.text.is_empty());
        if show == Some(true)
            && let Some(e) = inst.get("upgradePanel/missingIngredientsMessage")
        {
            set_text(&mut commands, e, readable(&s.text, |id| item_word(&ui, id)));
        }
    } else if state.refused_on.as_ref().is_some_and(|r| *r != on) {
        show = Some(false);
    }
    let Some(show) = show else { return };
    state.refused_on = show.then_some(on);
    for n in ["upgradePanel/upgradeLegend", "upgradePanel/missingIngredientsMessage"] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, show);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_queue_requests() {
        assert!(command("/loom up @Outfit off"));
        assert!(command("/project donate Moonstone 3"));
        assert!(!command("/trade Ada"));
        let q = std::mem::take(&mut *OUT.lock().unwrap());
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((net_io, gate, keys, build, refresh, clicks, error_box, chat_reply));
        s.initialize(&mut world).unwrap();
    }

    /// The Loom works in the Room, or at Gladrags while the Room is closed; elsewhere the line says where it is.
    #[test]
    fn the_loom_is_where_the_server_works_it() {
        assert_eq!(away_from_loom(false, false, true), None, "Gladrags while the Room is closed");
        assert_eq!(away_from_loom(true, true, false), None, "in the Room");
        assert_eq!(away_from_loom(false, false, false), Some("The Enchanted Loom is at Gladrags Wizardwear in Hogsmeade"));
        assert_eq!(away_from_loom(true, false, true), Some("The Enchanted Loom is in the Room of Requirement"), "Gladrags only while the Room is closed");
    }

    /// `/loom` away from Gladrags: no screen, one chat line.
    #[test]
    fn opening_away_from_the_loom_answers_in_chat() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<super::super::chat::HlChat>().insert_resource(CraftsView { open: true, ..default() }).add_systems(Update, gate);
        app.world_mut().spawn((crate::camera::LocalPlayer, GlobalTransform::from_translation(Vec3::new(0.0, 0.0, 0.0))));
        let keeper = app.world_mut().spawn((super::super::vendor::ShopCounter { id: SHOP.into(), name: "Augustus Hill".into() }, GlobalTransform::from_translation(Vec3::new(400.0, 0.0, 0.0)))).id();
        app.update();
        assert!(!app.world().resource::<CraftsView>().open);
        assert_eq!(app.world().resource::<super::super::chat::HlChat>().last_text(), Some("The Enchanted Loom is at Gladrags Wizardwear in Hogsmeade"));
        app.world_mut().entity_mut(keeper).insert(GlobalTransform::from_translation(Vec3::new(SHOP_M - 1.0, 0.0, 0.0)));
        app.world_mut().resource_mut::<CraftsView>().open = true;
        app.update();
        assert!(app.world().resource::<CraftsView>().open, "at Gladrags it opens");
    }

    /// Counts read in HL's colours: green with enough, red when short.
    #[test]
    fn short_counts_read_red() {
        let d = serde_json::json!({
            "HasIngredientsColor": { "SpecifiedColor": [0.16, 0.97, 0.0, 1.0] },
            "NotEnoughColor": { "SpecifiedColor": [0.97, 0.04, 0.03, 1.0] },
        });
        assert_eq!(count_color(&d, true), Some(Color::linear_rgba(0.16, 0.97, 0.0, 1.0)));
        assert_eq!(count_color(&d, false), Some(Color::linear_rgba(0.97, 0.04, 0.03, 1.0)));
        assert_eq!(count_color(&serde_json::json!({}), false), None, "no colour: the theme's error red stands in");
    }

    /// Item ids read as names; punctuation and other words stay.
    #[test]
    fn replies_name_items() {
        let name = |id: &str| match id {
            "Jobberknoll_Byproduct" => Some("Jobberknoll Feather".to_owned()),
            "Outfit_001_Rare" => Some("Undergarments".to_owned()),
            "level" => Some("Level".to_owned()),
            _ => None,
        };
        assert_eq!(readable("missing 6 x Jobberknoll_Byproduct, 10 Galleons", name), "missing 6 x Jobberknoll Feather, 10 Galleons");
        assert_eq!(readable("Outfit_001_Rare: offence level 2", name), "Undergarments: offence level 2");
        assert_eq!(readable("the Loom is closed", name), "the Loom is closed");
    }

    /// A reply with no screen open goes to chat (capitalised, ids named); with the Loom open it stays on the screen.
    #[test]
    fn closed_screen_replies_in_chat() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<HlUi>().init_resource::<super::super::chat::HlChat>().add_systems(Update, chat_reply);
        let reply = |app: &mut App, open: bool, at: f32| {
            let sync = CraftsSync { ok: false, text: "missing 6 x Jobberknoll_Byproduct".into(), ..Default::default() };
            app.insert_resource(CraftsView { sync: Some(sync), at, open });
            app.update();
            app.world().resource::<super::super::chat::HlChat>().last_text().map(str::to_owned)
        };
        assert_eq!(reply(&mut app, true, 1.0), None, "the Loom screen shows it");
        assert_eq!(reply(&mut app, false, 2.0).as_deref(), Some("Missing 6 x Jobberknoll Byproduct"));
    }

    /// RC60: the Loom opening closes a letter being written and keeps input blocked.
    #[test]
    fn loom_opening_closes_the_letter() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<InputBlocked>()
            .init_resource::<HlUi>()
            .init_resource::<HlLoomUi>()
            .init_resource::<CraftsView>()
            .insert_resource(super::super::trade::LetterDraft { to: Some("Ada".into()), ..default() })
            .add_systems(Update, keys);
        app.update();
        assert!(app.world().resource::<super::super::trade::LetterDraft>().to.is_some(), "closed Loom leaves the letter");
        app.world_mut().resource_mut::<CraftsView>().open = true;
        app.update();
        assert!(app.world().resource::<super::super::trade::LetterDraft>().to.is_none());
        assert!(app.world().resource::<InputBlocked>().0);
        app.world_mut().resource_mut::<InputBlocked>().0 = false;
        app.update();
        assert!(app.world().resource::<InputBlocked>().0, "kept blocked while the Loom is open");
    }
}
