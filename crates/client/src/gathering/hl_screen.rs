//! HL's own potion station and potting table screens (docs/design/hl-ui.md "Hooks", read from
//! the install by `crate::hlui`), bound to [`CraftView`]: `UI_BP_BrewingMenu` (recipe grid of
//! `UI_BP_BrewingRecipeButton`s, `UI_BP_BrewingDetails` with HL's ingredient rows, the
//! in-progress / complete pages) and `UI_BP_HerbologyMenu` (seed grid, `UI_BP_PottingDetails`).
//! Opened by `E` on a station ([`super::ui::CraftPanel`]); hover selects, click brews / plants,
//! `F` collects a finished brew / grown plant, `Esc` closes. Requests go out as the same
//! [`GatherInput`]s as everywhere else; the server decides. Only with `hlui::enabled()` — the
//! hand-built panel in [`super::ui`] stays for `OPENHL_HLUI=0`.
//!
//! Pages (HL's `ContentWidgetSwitcher`): brewing 0 recipes / 1 `InProgressDisplay` / 2
//! `BrewingComplete`; potting 0 seeds / 1 `ApplyItemsWidget` (HL's fertiliser page: only its
//! plant info is ours, all plots growing) / 2 `GrownWidget` (a plant ready). The in-progress and
//! done pages carry HL's `UI_BP_NurtureProgressDiamond` (`MM_UI_ProgressMeter` as
//! `MI_UI_NurtureProgressMeter`, filled from the job's start / ready times) with the item's icon.
//! HL's legend bar (`ScreenLegend`) shows the keys; refusals show in the details panel's `ErrorText`.
//!
//! Economy Stage C: the same screen serves the Room of Requirement plot (`ROR_PLOT_STATION`, its 6 or
//! 12 pots; `V` opens HL's Vivarium screen, [`super::vivarium_screen`]); a pot's harvests left show in
//! the plot line; the growing page carries HL's `UI_BP_HerbologyFertilizerButton` (click: spread one
//! `Fertiliser`, halving what is left of the cycle) or HL's "no fertilisers" line.
//!
//! rc99 (progression §7.1 tiers, rc98's server rules): a greenhouse table's pots and a station's cauldrons show as a
//! row on HL's item bar (an HL recipe button and a caption each: the item and its time, empty, or HL's lock and the
//! tier that opens it). Herbology 75 opens a fourth pot, Potioneering 100 a second cauldron, read from the skills in
//! [`crate::hlui::loom::CraftsView`] (asked for on each opening). A free slot keeps the recipe / seed page up while
//! the others run.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::crafts::{Craft, SkillInfo};
use shared::gathering::{CraftJob, GatherAction, JobKind, ROR_PLOT_STATION, StationKind};

use super::{CraftView, GatherInput, ui::CraftPanel};
use crate::{
    hlui::{
        HlUi,
        build::{HlInstance, bind_legend, desired_size, key_icon_id, keys_ready, set_image, set_opacity, set_shown, set_text, set_tint, spawn_widget},
        uimat::{HlMeterMaterial, METER_PATH_TEX, METER_RIPPLE_TEX, MeterParams},
    },
    inventory::PlayerInventory,
    ui_theme::{FontRole, UiTheme},
};

const BREWING: &str = "UI_BP_BrewingMenu";
const HERBOLOGY: &str = "UI_BP_HerbologyMenu";
const RECIPE_BUTTON: &str = "UI_BP_BrewingRecipeButton";
const LEGEND_ITEM: &str = "UI_BP_LegendItem";
const FERTILISER_BUTTON: &str = "UI_BP_HerbologyFertilizerButton";
const ICON_BUTTON: &str = crate::hlui::vendor::ICON_BUTTON;
const FERTILISER: &str = "Fertiliser";
/// `MI_UI_NurtureProgressMeter`'s meter texture.
const NURTURE_METER_TEX: &str = "/Game/UI/FX/Textures/UI_T_NurtureProgressMeterFill_4K";
const KEYS: [&str; 4] = ["Mouse_LeftClick", "F", "Esc", "V"];

/// `MI_UI_NurtureProgressMeter`'s parameters over `MM_UI_ProgressMeter`.
fn nurture_meter(amount: f32) -> MeterParams {
    MeterParams {
        state: Vec4::new(amount.clamp(0.0, 1.0), 1.0, 1.0, 0.05),
        meter_color: Vec4::ONE,
        unfill_color: Vec4::new(0.04, 0.04, 0.04, 0.0),
        charged_color: Vec4::ONE,
        ripple_color: Vec4::new(1.0, 0.375, 0.986, 1.0),
        extra: Vec4::new(0.4, 0.0, 0.0, 0.0),
    }
}

/// The in-progress / done pages that carry a progress diamond, per station kind.
fn meter_pages(kind: StationKind) -> [&'static str; 2] {
    if kind == StationKind::Brewing { ["InProgressDisplay", "BrewingComplete"] } else { ["ApplyItemsWidget", "GrownWidget"] }
}

#[derive(Resource, Default)]
struct Screen {
    /// The station the built screen is for.
    built_for: Option<(u64, StationKind)>,
    root: Option<Entity>,
    inst: Option<HlInstance>,
    built_scale: f32,
    /// Selected recipe / seed (hover).
    selected: Option<String>,
    key: u64,
    /// The grid's own key (rebuilt only when what it lists changes, not every countdown second).
    list_key: u64,
    /// HL's progress diamond materials: (page, material).
    meters: Vec<(&'static str, Handle<HlMeterMaterial>)>,
    /// Economy Stage C: HL's fertiliser button on the growing page (its holder).
    fert: Option<Entity>,
    /// RC60: the fertiliser button's icon image node, until HL's icon is bound to it (the icon loads after
    /// the button spawns, and the image sits in the nested `Icon/` instance, not at `TheImage`).
    fert_img: Option<Entity>,
    /// rc99: the pots / cauldrons row on HL's item bar.
    bar: Option<Bar>,
    /// rc99: the station the skills were last asked for (each opening asks once).
    synced_for: Option<(u64, StationKind)>,
}

/// RC60: the image node of an icon button instance: `TheImage`, or a nested `<Instance>/TheImage`.
fn icon_image(b: &HlInstance) -> Option<Entity> {
    b.get("TheImage").or_else(|| b.get("Icon/TheImage")).or_else(|| {
        let mut k: Vec<&String> = b.names.keys().filter(|k| k.ends_with("/TheImage")).collect();
        k.sort();
        k.first().and_then(|k| b.get(k))
    })
}

/// Economy Stage C: on the fertiliser button.
#[derive(Component)]
struct FertilisePick;

/// rc99: one pot or cauldron on a station.
#[derive(Clone, Debug, PartialEq)]
enum Slot {
    /// Holds this job (an index into the station's jobs).
    Busy(usize),
    Free,
    /// Opens at this craft tier (progression §7.1).
    Locked(Craft, u16),
}

/// rc99: the tier that adds a station's last slot (progression §7.1, rc98's server rules): Herbology 75 a fourth
/// greenhouse pot, Potioneering 100 a second cauldron. The Room of Requirement plot's pots come from its rent.
fn tier_slot(kind: StationKind, station: u64) -> Option<(Craft, u16)> {
    match kind {
        _ if station == ROR_PLOT_STATION => None,
        StationKind::Brewing => Some((Craft::Potioneering, 100)),
        StationKind::Potting => Some((Craft::Herbology, 75)),
    }
}

/// A job's place on its station: pot `i` (`pot:<id>:<i>`, `plot:<i>`), cauldron 0 (`brew:<id>`) or 1 (`brew:<id>:2`).
fn slot_index(kind: StationKind, j: &CraftJob) -> Option<usize> {
    match (kind, j.slot.as_str()) {
        (StationKind::Brewing, "") => Some(0),
        (StationKind::Brewing, "2") => Some(1),
        (StationKind::Brewing, _) => None,
        (StationKind::Potting, s) => s.parse().ok(),
    }
}

/// rc99: the station's slots in order. `base` is what every player has (a table's three pots, one cauldron, the
/// plot's rented pots); the tier slot follows, free once `skills` reach it, else locked. A job past what the skill
/// allows now (a pot planted before a skill drop) still shows where it is.
fn slots(kind: StationKind, station: u64, jobs: &[CraftJob], skills: &[SkillInfo], base: usize) -> Vec<Slot> {
    let tier = tier_slot(kind, station);
    let points = |c: Craft| skills.iter().find(|s| s.craft == c).map_or(0, |s| s.points);
    let open = base + usize::from(tier.is_some_and(|(c, at)| points(c) >= at));
    let placed: Vec<Option<usize>> = jobs.iter().map(|j| slot_index(kind, j)).collect();
    let n = placed.iter().flatten().map(|i| i + 1).chain([base + usize::from(tier.is_some())]).max().unwrap_or(0);
    let mut v: Vec<Slot> = (0..n)
        .map(|i| match placed.iter().position(|p| *p == Some(i)) {
            Some(j) => Slot::Busy(j),
            None if i < open => Slot::Free,
            None => tier.map_or(Slot::Free, |(c, at)| Slot::Locked(c, at)),
        })
        .collect();
    v.extend(placed.iter().enumerate().filter(|(_, p)| p.is_none()).map(|(j, _)| Slot::Busy(j)));
    v
}

/// Which page: 0 pick a recipe / seed, 1 in progress, 2 done. A finished job comes first (`F` takes it); then a
/// free slot lets the player start another while the rest run. rc104: a lesson practical's class job running alone
/// shows as in progress (it has a slot of its own, so the student's free slots would otherwise hide it).
fn page_for(slots: &[Slot], jobs: &[CraftJob], now: i64) -> usize {
    let class_only = !jobs.is_empty() && jobs.iter().all(|j| j.slot == shared::school::practical::CLASS_POT);
    if jobs.iter().any(|j| j.ready_at <= now) {
        2
    } else if class_only {
        1
    } else if jobs.is_empty() || slots.contains(&Slot::Free) {
        0
    } else {
        1
    }
}

/// rc105: HL's ingredient count colour (`UI_BP_IngredientRequirement`'s `SetInventoryCount` sets a `UI_DT_ColorTable`
/// tag: green when the player carries enough, red when short).
fn count_tag(have: u32, need: u32) -> &'static str {
    if have >= need { "UI.BaseColors.Green" } else { "UI.BaseColors.Red" }
}

/// rc105: the growing page offers fertiliser (HL's button or its "no fertilisers" line) only for the student's own
/// pots: not while it shows a lesson's class pot, and not for one (the server refuses to fertilise it).
fn fertilisable(focus: Option<&CraftJob>, jobs: &[CraftJob], now: i64) -> bool {
    let class = |j: &CraftJob| j.slot == shared::school::practical::CLASS_POT;
    !focus.is_some_and(class) && jobs.iter().any(|j| j.kind == JobKind::Grow && j.ready_at > now && !j.fertilised && !class(j))
}

/// The job the pages show: the finished one `F` takes (the server takes the first ready slot in its key order), else
/// the one finishing soonest.
fn focus(jobs: &[CraftJob], now: i64) -> Option<&CraftJob> {
    jobs.iter().filter(|j| j.ready_at <= now).min_by(|a, b| a.slot.cmp(&b.slot)).or_else(|| jobs.iter().min_by_key(|j| j.ready_at))
}

/// The bar's slot row (design px): its width (between the ornaments of HL's brackets), the gap between slots, a slot's
/// icon and its caption's font size (the caption sits under the icon, both inside the bar's 68 px band).
const BAR_ROOM: f32 = 520.0;
const BAR_GAP: f32 = 12.0;
const BAR_ICON: f32 = 34.0;
const BAR_FONT: f32 = 15.0;
/// HL's item bar: the bracket row's width (the bar's 740 px less its 8 px padding each side), how far each half
/// reaches under the other (HL's -45 px slot padding) and a bracket's ring (the row's slots stay between the rings).
const BAR_INSIDE: f32 = 724.0;
const BRACKET_OVERLAP: f32 = 45.0;
const BRACKET_RING: f32 = 86.0;
/// rc105: a bracket half's width, as UMG's Fill lays it out: half the row plus both overlaps (407 px). rc99's 362
/// (half of 634 + 45) left 90 px empty at the right, so the brackets sat 45 px left of the slots and the station's
/// name, and a fifth slot's caption touched the right ring.
const BRACKET_HALF: f32 = (BAR_INSIDE + 2.0 * BRACKET_OVERLAP) / 2.0;
// The slot row stays between the rings.
const _: () = assert!(BAR_ROOM <= BAR_INSIDE - 2.0 * BRACKET_RING);

/// rc104: HL's fill spacers between a row's value and its next label, per page (see `build`), and the least gap they
/// keep (design px).
const SPREAD_SPACERS: [&str; 5] = ["RecipeSelection/brewingDetails/Spacer_64", "InProgressDisplay/Spacer_64", "BrewingComplete/Spacer_49", "ApplyItemsWidget/Spacer_75", "GrownWidget/Spacer_49"];
const ROW_GAP: f32 = 24.0;
/// rc104: the potion station's site name, bottom padding: 0 lands it where the potting table's sits (on the bar's
/// bottom edge, under the slot captions; HL's own 10 lifted it into the captions, -25 dropped it 25 px lower).
const NAME_DROP: f32 = 0.0;

/// rc104: a fill spacer that takes its row's free space (flex-basis 0, grow 1) and keeps at least [`ROW_GAP`].
fn spread(n: &mut Node, scale: f32) {
    n.width = Val::Auto;
    n.flex_basis = px(0);
    n.flex_grow = 1.0;
    n.flex_shrink = 0.0;
    n.min_width = px(ROW_GAP * scale);
}

/// rc104: an ingredient row's icon overlay fills HL's 50 px icon box; each image layer fills the overlay, inset by its
/// slot padding (absolute, so its 128 px brush no longer sizes anything).
fn fill_box(n: &mut Node) {
    (n.min_width, n.min_height, n.width, n.height) = (px(0), px(0), percent(100), percent(100));
}

fn fill_inset(n: &mut Node) {
    let m = n.margin;
    n.position_type = PositionType::Absolute;
    (n.left, n.top, n.right, n.bottom) = (m.left, m.top, m.right, m.bottom);
    (n.min_width, n.min_height, n.width, n.height, n.margin) = (px(0), px(0), Val::Auto, Val::Auto, UiRect::DEFAULT);
}

/// rc104: HL's progress diamond (`UI_BP_NurtureProgressDiamond`, 512 design px) and the done pages' canvas slot for it
/// (200 px).
const DIAMOND: f32 = 512.0;
const DIAMOND_SLOT: f32 = 200.0;

/// rc104: the done pages' diamond drawn at its slot's size: (scale, translation in logical px). The content box sits at
/// the slot's top left and scales about its own centre, so it moves back by half the size difference.
fn diamond_fit(scale: f32) -> (f32, f32) {
    (DIAMOND_SLOT / DIAMOND, (DIAMOND_SLOT - DIAMOND) / 2.0 * scale)
}

/// rc99: the bar's slot row (greenhouse tables and potion stations): one HL recipe button and a caption per slot.
struct Bar {
    row: Entity,
    /// The slots it was built for (rebuilt when one changes kind or item).
    sig: Vec<(u8, String)>,
    chips: Vec<(HlInstance, Entity)>,
}

/// On a recipe / seed button: what clicking it asks for.
#[derive(Component, Clone)]
struct Pick(String);

pub fn register(app: &mut App) {
    app.init_resource::<Screen>().add_systems(Update, (build, refresh, clicks, fertilise_clicks, collect_key).chain().in_set(crate::net::NetSet));
}

/// `uipreview brewpick`'s `craftsel:<id>` step: select a recipe / seed as a hover would.
pub(crate) fn preview_select(w: &mut World, id: &str) {
    if let Some(mut st) = w.get_resource_mut::<Screen>() {
        st.selected = Some(id.to_owned());
    }
}

fn label(ui: &HlUi, id: &str) -> String {
    ui.item_name(id).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id))
}

fn secs(s: i64) -> String {
    if s >= 60 { format!("{}m {:02}s", s / 60, s % 60) } else { format!("{}s", s.max(0)) }
}

#[allow(clippy::too_many_arguments)]
fn build(
    mut commands: Commands,
    panel: Res<CraftPanel>,
    view: Res<CraftView>,
    mut st: ResMut<Screen>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut mats: ResMut<Assets<HlMeterMaterial>>,
    school: Option<Res<crate::school::SchoolView>>,
) {
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    if st.built_for != panel.open || (st.root.is_some() && (scale - st.built_scale).abs() > 0.01) {
        if let Some(r) = st.root.take() {
            commands.entity(r).despawn();
        }
        st.inst = None;
        st.built_for = None;
        st.selected = None;
        st.meters.clear();
        st.fert = None;
        st.fert_img = None;
        st.bar = None;
    }
    // rc99: the skills decide the tier slots; ask for them fresh on each opening (`/craft` = `CraftsRequest::Sync`).
    if st.synced_for != panel.open {
        st.synced_for = panel.open;
        if panel.open.is_some() {
            crate::hlui::loom::command("/craft");
        }
    }
    let Some((station, kind)) = panel.open else { return };
    let menu = if kind == StationKind::Brewing { BREWING } else { HERBOLOGY };
    ui.request(menu);
    ui.request(RECIPE_BUTTON);
    ui.request(LEGEND_ITEM);
    ui.request(FERTILISER_BUTTON);
    ui.request(ICON_BUTTON);
    ui.request_icons([FERTILISER]);
    let meter_paths = [METER_PATH_TEX, METER_RIPPLE_TEX, NURTURE_METER_TEX];
    ui.request_images(meter_paths);
    let glyphs = keys_ready(&mut ui, &KEYS);
    let meter_tex = meter_paths.map(|p| ui.image(p).map(|(h, _)| h));
    let tex_settled = meter_paths.iter().all(|p| !ui.image_pending(p));
    // rc101: the class potion's icon too (its recipe may not be known yet).
    let class_potion = school.as_deref().and_then(crate::school::class_potion_now).map(str::to_owned);
    // rc104: the recipes' ingredients too (the details panel's rows showed no icon).
    let ids: Vec<String> = view.sync.recipes.iter().flat_map(|r| std::iter::once(r.potion.clone()).chain(r.ingredients.iter().map(|i| i.id.clone()))).chain(view.sync.plants.iter().flat_map(|p| [p.seed.clone(), p.product.clone()])).chain(class_potion).chain(view.sync.jobs.iter().map(|j| j.item.clone())).collect();
    ui.request_icons(ids.iter().map(String::as_str));
    if st.root.is_some() || !theme.settled() || ui.ready(menu).is_none() || ui.ready(RECIPE_BUTTON).is_none() || ui.ready(LEGEND_ITEM).is_none() || ui.ready(FERTILISER_BUTTON).is_none() || ui.ready(ICON_BUTTON).is_none() || !glyphs || !tex_settled {
        return;
    }
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, BackgroundColor(Color::srgba(0.02, 0.02, 0.04, 0.6)), GlobalZIndex(500), Name::new("HL craft screen")))
        .id();
    let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, menu, Some(root), None, scale, sf) else { return };
    if let Some(t) = inst.get("titleText") {
        let title = if kind == StationKind::Brewing { ui.loc("PotionStation").unwrap_or("Potions Station") } else { ui.loc("PottingTable").unwrap_or("Potting Table") };
        set_text(&mut commands, t, title.to_uppercase());
    }
    // Controller-only bits (d-pad paging between sites) and the tutorial / error chrome.
    for hide in ["LeftButtonOverlay", "RightButtonOverlay", "ErrorWarningBox", "WarningBox"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    // HL's legend bar: brew / select, collect or harvest (F), back (Esc).
    if let Some(panel) = inst.get("ScreenLegend/ParentLegendPanel") {
        let brewing = kind == StationKind::Brewing;
        let pick = if brewing { ui.loc("Legend_BrewPotion").unwrap_or("Brew Potion") } else { ui.loc("Legend_SelectNB").unwrap_or("Select") }.to_owned();
        let take = if brewing { ui.loc("Menu_Collect").unwrap_or("Collect") } else { ui.loc("Legend_HarvestByproduct").unwrap_or("Harvest") }.to_owned();
        let back = ui.loc("Legend_BackNoButton").unwrap_or("Back").to_owned();
        // Economy Stage C: the plot's way into the Vivarium.
        let room = (station == ROR_PLOT_STATION).then(|| (&KEYS[3..4], ui.loc("Vivarium").unwrap_or("Vivarium").to_owned()));
        for (keys, label) in [(&KEYS[0..1], pick), (&KEYS[1..2], take), (&KEYS[2..3], back)].into_iter().chain(room) {
            let node = Node { margin: UiRect::horizontal(px(12.0 * scale)), min_height: px(40.0 * scale), ..default() };
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(node), scale, sf) {
                bind_legend(&mut commands, &ui, &l, keys, &label, scale);
            }
        }
    }
    if let Some(e) = inst.get("ScreenLegend/CategoryLabel") {
        set_shown(&mut commands, e, false);
    }
    // The done pages' key: HL's F glyph instead of a typed key.
    let f_glyph = ui.icon(&key_icon_id("F"));
    for (row, text) in [("BrewingComplete/pickUpText", "BrewingComplete/ButtonText"), ("GrownWidget/pickUpText", "GrownWidget/ButtonText")] {
        let (Some(row), Some(text)) = (inst.get(row), inst.get(text)) else { continue };
        match &f_glyph {
            Some(img) => {
                set_shown(&mut commands, text, false);
                let g = commands.spawn((ImageNode::new(img.clone()), Node { height: px(40.0 * scale), aspect_ratio: Some(1.0), align_self: AlignSelf::Center, ..default() })).id();
                commands.entity(row).insert_children(0, &[g]);
            }
            None => set_text(&mut commands, text, "F"),
        }
    }
    // The fact-sheet lines on the in-progress / done pages: HL wraps them from code; unwrapped,
    // one long line widened the whole page off to the left. Cap them to the page's panel.
    for page in ["InProgressDisplay", "BrewingComplete", "ApplyItemsWidget", "GrownWidget"] {
        for t in ["FactSheetText", "RecipeTitleText", "PlantNameText"] {
            if let Some(e) = inst.get(&format!("{page}/{t}")) {
                let w = px(320.0 * scale);
                commands.entity(e).entry::<Node>().and_modify(move |mut n| {
                    n.max_width = w;
                    n.flex_shrink = 1.0;
                });
            }
        }
    }
    // rc104: the "value, then the next label" rows ("Brewing Time: 12s ... Yield: 2", "Harvest Byproduct ... Yield: 5"):
    // HL's fill spacer between the halves laid out at 0 px (our builder sizes a stretched row's fill slot to content),
    // so they ran together ("12sYIELD"). The spacer takes the row's free space, never less than a gap.
    for sp in SPREAD_SPACERS {
        if let Some(e) = inst.get(sp) {
            commands.entity(e).entry::<Node>().and_modify(move |mut n| spread(&mut n, scale));
        }
    }
    // rc104: the recipe's ingredient rows: HL's icon box is 50 px (`SizeBox_0`), but its hex back, icon and outline kept
    // their 128 px brush minimums and spilled over the rows below (the rows overlapped). They fill the box instead.
    for k in 1..=3 {
        for w in ["Overlay_0", "hexBack", "ingredientIcon", "outline"] {
            if let Some(e) = inst.get(&format!("RecipeSelection/brewingDetails/ingredient{k}/{w}")) {
                let f = if w == "Overlay_0" { fill_box } else { fill_inset };
                commands.entity(e).entry::<Node>().and_modify(move |mut n| f(&mut n));
            }
        }
    }
    // rc104: the done pages' progress diamond: HL's 512 px diamond sits in a 200 px canvas slot, and our scale box
    // doesn't scale its content down, so it spilled over the title, text and the collect row. Drawn at the slot's size,
    // centred on it (a render transform: layout unchanged).
    let (k, t) = diamond_fit(scale);
    // Its shadow is centred on the same box (it showed as a black diamond behind the collect row).
    for page in ["BrewingComplete", "GrownWidget"] {
        for w in ["Overlay_1", "Shadow"] {
            if let Some(e) = inst.get(&format!("{page}/progressMeter/{w}")) {
                commands.entity(e).insert(UiTransform { translation: Val2::px(t, t), scale: Vec2::splat(k), ..default() });
            }
        }
    }
    // rc104: the site's name under the bar. HL collapses it on the potion station (shown on the potting table, under
    // the bar); shown on both, placed as the potting table places it.
    if kind == StationKind::Brewing
        && let Some(e) = inst.get("PlotNameText")
    {
        set_shown(&mut commands, e, true);
        let m = px(NAME_DROP * scale);
        commands.entity(e).entry::<Node>().and_modify(move |mut n| n.margin.bottom = m);
    }
    // HL's progress diamonds on the in-progress / done pages.
    if let [Some(path), Some(ripple), Some(meter)] = meter_tex {
        for page in meter_pages(kind) {
            if let Some(e) = inst.get(&format!("{page}/progressMeter/progressMeter")) {
                let h = mats.add(HlMeterMaterial { params: nurture_meter(0.0), meter: meter.clone(), path: path.clone(), ripple: ripple.clone() });
                commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
                st.meters.push((page, h));
            }
        }
    }
    // rc99: a greenhouse table's pots and a station's cauldrons as a row on HL's item bar (in place of its contents
    // line); the Room of Requirement plot (up to 12 pots) keeps the line.
    if station != ROR_PLOT_STATION
        && let Some(bar) = inst.get("ItemBar")
    {
        for t in ["PlotContentsText", "SiteContentsText"] {
            if let Some(e) = inst.get(t) {
                set_shown(&mut commands, e, false);
            }
        }
        // HL's brackets: each half of the bar's `HorizontalBox` fills (UMG `Fill` 1.0) and overlaps the other by
        // 45 px, its bracket at the far end (laid out unfilled, both brackets sat at the left).
        for half in ["left", "Right", "right"] {
            if let Some(e) = inst.get(half) {
                let w = px(BRACKET_HALF * scale);
                commands.entity(e).entry::<Node>().and_modify(move |mut n| {
                    n.width = w;
                    n.flex_shrink = 0.0;
                });
            }
        }
        let row = Node {
            // HL's overlay: the bar's one cell, over its brackets.
            grid_row: GridPlacement::start(1),
            grid_column: GridPlacement::start(1),
            width: px(BAR_ROOM * scale),
            justify_self: JustifySelf::Center,
            align_self: AlignSelf::Center,
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            column_gap: px(BAR_GAP * scale),
            ..default()
        };
        let row = commands.spawn((row, ZIndex(3), Name::new("rc99 slots"), ChildOf(bar))).id();
        st.bar = Some(Bar { row, sig: vec![], chips: vec![] });
    }
    st.root = Some(root);
    st.inst = Some(inst);
    st.built_for = Some((station, kind));
    st.built_scale = scale;
    st.key = 0;
}

fn refresh(
    mut commands: Commands,
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    inv: Res<PlayerInventory>,
    mut st: ResMut<Screen>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    children: Query<&Children>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut mats: ResMut<Assets<HlMeterMaterial>>,
    crafts: Option<Res<crate::hlui::loom::CraftsView>>,
    school: Option<Res<crate::school::SchoolView>>,
) {
    let (Some(inst), Some((station, kind))) = (st.inst.clone(), st.built_for) else { return };
    // rc100: a Herbology practical's class seed (the class's, not carried), offered first on a greenhouse table.
    let class_seed = school.as_deref().and_then(crate::school::class_seed_now).filter(|_| kind == StationKind::Potting && station != ROR_PLOT_STATION);
    // rc101: a Potions practical's class potion (the class supplies the ingredients and teaches the recipe), offered first.
    let class_potion = school.as_deref().and_then(crate::school::class_potion_now).filter(|_| kind == StationKind::Brewing);
    let now = time.elapsed_secs();
    let snow = view.server_now(now);
    let have = |id: &str| inv.items.iter().find(|s| s.id == id).map_or(0, |s| s.qty);
    let jobs: Vec<_> = view.jobs_at(station).cloned().collect();
    let skills: &[SkillInfo] = crafts.as_ref().and_then(|c| c.sync.as_ref()).map_or(&[], |s| s.skills.as_slice());
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (format!("{:?}{:?}{:?}", view.sync, inv.items, st.selected), skills, view.last.as_ref().map(|l| l.1.to_bits()), snow, ui.icon("Edurus").is_some(), class_seed, class_potion).hash(&mut h);
        h.finish()
    };
    let list_key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (format!("{:?}{:?}{:?}{:?}", view.sync.recipes, view.sync.plants, inv.items, st.selected), ui.icon("Edurus").is_some(), class_seed, class_potion).hash(&mut h);
        h.finish()
    };
    if key == st.key {
        return;
    }
    st.key = key;
    let sf = win.single().map(|w| w.scale_factor()).unwrap_or(1.0);
    let scale = st.built_scale;
    let set = |commands: &mut Commands, name: &str, s: String| {
        if let Some(e) = inst.get(name) {
            set_text(commands, e, s);
        }
    };
    let show = |commands: &mut Commands, name: &str, on: bool| {
        if let Some(e) = inst.get(name) {
            set_shown(commands, e, on);
        }
    };
    let refused = view.last.as_ref().filter(|(r, at)| !r.ok && now - at < 5.0).map(|(r, _)| r.text.clone());
    // rc99: pots / cauldrons, with the tier ones (rc98) free or locked.
    let base = match kind {
        _ if station == ROR_PLOT_STATION => view.sync.plot.pots.iter().map(|p| *p as usize).sum(),
        StationKind::Brewing => 1,
        StationKind::Potting => 3,
    };
    let slots = slots(kind, station, &jobs, skills, base);
    let page = page_for(&slots, &jobs, snow);
    let focus = focus(&jobs, snow).cloned();
    // A server refusal shows in the details panel's own error row (HL's `ErrorText`, below);
    // HL's full-screen `ErrorWarningBox` stays hidden (it covered the details with the same text).
    // The progress diamonds: the shown job's fraction, and its icon.
    if let Some(j) = &focus {
        let span = (j.ready_at - j.started).max(1) as f32;
        let frac = ((snow - j.started) as f32 / span).clamp(0.0, 1.0);
        for (page, h) in &st.meters {
            if let Some(mut m) = mats.get_mut(h)
                && (m.params.state.x - frac).abs() > 1e-3
            {
                m.params = nurture_meter(frac);
            }
            if let (Some(e), Some(img)) = (inst.get(&format!("{page}/progressMeter/MainImage")), ui.icon(&j.item)) {
                set_image(&mut commands, e, img);
            }
        }
    }
    if let Some(sw) = inst.get("ContentWidgetSwitcher") {
        crate::hlui::anim::set_switcher(&mut commands, &children, sw, page);
    }
    // Bottom bar: the site and what's on it.
    set(&mut commands, "PlotNameText", if kind == StationKind::Brewing { ui.loc("PotionStation").unwrap_or("Potions Station").to_owned() } else { ui.loc("PottingTable").unwrap_or("Potting Table").to_owned() });
    // Economy Stage C: a pot's harvests (this one and those left) after its time.
    let harvests = |j: &shared::gathering::CraftJob| if j.kind == JobKind::Grow && j.left >= 0 { format!(" ({})", j.left + 1) } else { String::new() };
    let left = |j: &CraftJob| if j.ready_at <= snow { "ready".to_owned() } else { secs(j.ready_at - snow) };
    if st.bar.is_none() {
        let contents = jobs.iter().map(|j| format!("{} {}{}", label(&ui, &j.item), left(j), harvests(j))).collect::<Vec<_>>().join("   ");
        set(&mut commands, if kind == StationKind::Brewing { "SiteContentsText" } else { "PlotContentsText" }, contents);
    }
    // rc99: the slot row: the item growing / brewing and its time, an empty slot, or a locked one and what opens it.
    if let Some(bar) = st.bar.as_mut() {
        let sig: Vec<(u8, String)> = slots
            .iter()
            .map(|s| match s {
                Slot::Busy(j) => (0, jobs[*j].item.clone()),
                Slot::Free => (1, String::new()),
                Slot::Locked(c, at) => (2, format!("{c:?}{at}")),
            })
            .collect();
        if sig != bar.sig {
            if let Ok(kids) = children.get(bar.row) {
                for k in kids.iter() {
                    commands.entity(k).despawn();
                }
            }
            bar.chips.clear();
            bar.sig = sig.clone();
            for s in &slots {
                let chip = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::Center, row_gap: px(2.0 * scale), flex_shrink: 0.0, ..default() }, ChildOf(bar.row))).id();
                let holder = Node { width: px(BAR_ICON * scale), height: px(BAR_ICON * scale), flex_shrink: 0.0, ..default() };
                // HL's button built at icon size (its frame brush has a fixed minimum at full size).
                let k = BAR_ICON / desired_size(&ui, RECIPE_BUTTON).max_element().max(BAR_ICON);
                let Some((bh, b)) = spawn_widget(&mut commands, &ui, &theme, RECIPE_BUTTON, Some(chip), Some(holder), scale * k, sf) else { continue };
                set_opacity(&mut commands, bh, 1.0);
                let locked = matches!(s, Slot::Locked(..));
                for (w, on) in [("lockIcon", locked), ("DisabledOverlay", locked), ("errorOverlay", false), ("TutorialHighlight", false), ("starburst", false), ("highlight", false)] {
                    if let Some(e) = b.get(w) {
                        set_shown(&mut commands, e, on);
                    }
                }
                let dim = !matches!(s, Slot::Busy(_));
                let caption = commands.spawn((theme.text("", BAR_FONT * scale, if dim { theme.dim } else { Color::WHITE }, FontRole::Header), Node { flex_shrink: 0.0, ..default() }, ChildOf(chip))).id();
                bar.chips.push((b, caption));
            }
        }
        for (s, (b, caption)) in slots.iter().zip(&bar.chips) {
            // The item's own icon only (HL's authored placeholder bottle stays hidden).
            let icon = if let Slot::Busy(j) = s { ui.icon(&jobs[*j].item) } else { None };
            if let Some(e) = b.get("RecipeImage") {
                set_shown(&mut commands, e, icon.is_some());
            }
            let text = match s {
                Slot::Busy(j) => {
                    if let (Some(e), Some(img)) = (b.get("RecipeImage"), ui.icon(&jobs[*j].item)) {
                        set_image(&mut commands, e, img);
                    }
                    format!("{}{}", left(&jobs[*j]), harvests(&jobs[*j]))
                }
                Slot::Free => ui.loc("Menu_Empty").unwrap_or("Empty").to_owned(),
                Slot::Locked(c, at) => format!("{} {at}", c.name()),
            };
            set_text(&mut commands, *caption, text);
        }
    }
    let (list, details) = if kind == StationKind::Brewing { ("RecipeSelection/RecipeButtonGrid", "RecipeSelection/brewingDetails") } else { ("SeedSelectionWidget/SeedList", "SeedSelectionWidget/plotDetails") };
    // The grid: one HL recipe button per known recipe / carried seed.
    let picks: Vec<(String, String, bool)> = if kind == StationKind::Brewing {
        let class = class_potion.map(|p| (p.to_owned(), p.to_owned(), true));
        class.into_iter().chain(view.sync.recipes.iter().filter(|r| Some(r.potion.as_str()) != class_potion).map(|r| (r.potion.clone(), r.potion.clone(), r.ingredients.iter().all(|i| have(&i.id) >= i.qty)))).collect()
    } else {
        let class = class_seed.and_then(|s| view.sync.plants.iter().find(|p| p.seed == s)).map(|p| (p.seed.clone(), p.product.clone(), true));
        class.into_iter().chain(view.sync.plants.iter().filter(|p| have(&p.seed) > 0 && Some(p.seed.as_str()) != class_seed).map(|p| (p.seed.clone(), p.product.clone(), true))).collect()
    };
    let rebuild_list = list_key != st.list_key;
    st.list_key = list_key;
    if let Some(grid) = inst.get(list).filter(|_| rebuild_list) {
        set_shown(&mut commands, grid, true);
        set_opacity(&mut commands, grid, 1.0);
        info!("gathering: HL {} screen: page {page}, {} entr(y/ies)", if kind == StationKind::Brewing { "brewing" } else { "herbology" }, picks.len());
        if let Ok(kids) = children.get(grid) {
            for k in kids.iter() {
                commands.entity(k).despawn();
            }
        }
        let cell = desired_size(&ui, RECIPE_BUTTON).max(Vec2::splat(96.0));
        commands.entity(grid).entry::<Node>().and_modify(move |mut n| {
            n.display = Display::Grid;
            n.grid_template_columns = vec![RepeatedGridTrack::px(4, cell.x * scale)];
            n.column_gap = px(8.0 * scale);
            n.row_gap = px(8.0 * scale);
        });
        for (id, icon, ok) in &picks {
            let holder = Node { width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((bh, b)) = spawn_widget(&mut commands, &ui, &theme, RECIPE_BUTTON, Some(grid), Some(holder), scale, sf) else { continue };
            set_opacity(&mut commands, bh, 1.0);
            for (w, on) in [("lockIcon", false), ("errorOverlay", false), ("TutorialHighlight", false), ("starburst", false), ("DisabledOverlay", !ok), ("highlight", st.selected.as_deref() == Some(id.as_str()))] {
                if let Some(e) = b.get(w) {
                    set_shown(&mut commands, e, on);
                }
            }
            if let (Some(e), Some(img)) = (b.get("RecipeImage"), ui.icon(icon)) {
                set_image(&mut commands, e, img);
            }
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(Pick(id.clone()));
            }
        }
    }
    show(&mut commands, "SeedSelectionWidget/NoSeedsText", picks.is_empty() && kind == StationKind::Potting);
    // Details of the selected (or first) entry.
    let sel = st.selected.clone().or_else(|| picks.first().map(|p| p.0.clone()));
    show(&mut commands, details, sel.is_some());
    if let Some(e) = inst.get(details) {
        // HL fades the details panel in (authored at opacity 0).
        set_opacity(&mut commands, e, 1.0);
    }
    if let Some(id) = &sel {
        let d = |w: &str| format!("{details}/{w}");
        if class_potion == Some(id.as_str()) {
            // rc101: the class potion brews on the lesson's clock with the class's ingredients: no HL time or ingredient rows.
            set(&mut commands, &d("detailsTitle"), label(&ui, id).to_uppercase());
            set(&mut commands, &d("detailsDescription"), ui.loc(&format!("{id}_desc")).or_else(|| ui.loc(&format!("{id}_Desc"))).unwrap_or("").to_owned());
            for w in ["brewLabel", "time", "ingredient1", "ingredient2", "ingredient3"] {
                show(&mut commands, &d(w), false);
            }
            set(&mut commands, &d("yieldLabel"), ui.loc("Menu_Yield").unwrap_or("Yield:").to_owned());
            set(&mut commands, &d("Yield"), "1".to_owned());
        } else if kind == StationKind::Brewing {
            let Some(r) = view.sync.recipes.iter().find(|r| &r.potion == id) else { return };
            for w in ["brewLabel", "time"] {
                show(&mut commands, &d(w), true);
            }
            set(&mut commands, &d("detailsTitle"), label(&ui, &r.potion).to_uppercase());
            set(&mut commands, &d("detailsDescription"), ui.loc(&format!("{}_desc", r.potion)).or_else(|| ui.loc(&format!("{}_Desc", r.potion))).unwrap_or("").to_owned());
            set(&mut commands, &d("brewLabel"), ui.loc("Menu_Brewing_Time").unwrap_or("Brewing Time:").to_owned());
            set(&mut commands, &d("time"), secs(r.brew_s as i64));
            set(&mut commands, &d("yieldLabel"), ui.loc("Menu_Yield").unwrap_or("Yield:").to_owned());
            set(&mut commands, &d("Yield"), r.yield_qty.to_string());
            for k in 0..3 {
                let row = format!("{details}/ingredient{}", k + 1);
                let ing = r.ingredients.get(k);
                show(&mut commands, &row, ing.is_some());
                let Some(i) = ing else { continue };
                set(&mut commands, &format!("{row}/ItemName"), label(&ui, &i.id));
                set(&mut commands, &format!("{row}/CurrentCount"), have(&i.id).to_string());
                set(&mut commands, &format!("{row}/MaxCount"), i.qty.to_string());
                if let Some(c) = theme.color(count_tag(have(&i.id), i.qty)) {
                    for w in ["CurrentCount", "Slash", "MaxCount"] {
                        if let Some(e) = inst.get(&format!("{row}/{w}")) {
                            set_tint(&mut commands, e, c);
                        }
                    }
                }
                if let (Some(e), Some(img)) = (inst.get(&format!("{row}/ingredientIcon")), ui.icon(&i.id)) {
                    set_image(&mut commands, e, img);
                }
            }
        } else if let Some(p) = view.sync.plants.iter().find(|p| &p.seed == id) {
            set(&mut commands, &d("detailsTitle"), label(&ui, &p.seed).to_uppercase());
            set(&mut commands, &d("detailsDescription"), ui.loc(&format!("{}_Desc", p.seed)).or_else(|| ui.loc(&format!("{}_desc", p.seed))).unwrap_or("").to_owned());
            set(&mut commands, &d("GrowthTimeText"), secs(p.grow_s as i64));
            // rc100: the class seed grows on the lesson's clock, not HL's: no HL time for it.
            show(&mut commands, &d("growthTimeBox"), class_seed != Some(p.seed.as_str()));
            set(&mut commands, &d("PlotSizeText"), ["Small", "Medium", "Large"][p.size.min(2) as usize].to_owned());
        }
        show(&mut commands, &d("ErrorText"), refused.is_some());
        if let Some(t) = &refused {
            set(&mut commands, &d("ErrorTextMain"), t.clone());
        }
    }
    // In progress / complete pages (brewing).
    if let Some(j) = focus.as_ref().filter(|j| j.kind == JobKind::Brew) {
        for page in ["InProgressDisplay", "BrewingComplete"] {
            set(&mut commands, &format!("{page}/RecipeTitleText"), label(&ui, &j.item).to_uppercase());
            set(&mut commands, &format!("{page}/FactSheetText"), ui.loc(&format!("{}_desc", j.item)).unwrap_or("").to_owned());
        }
        set(&mut commands, "InProgressDisplay/brewLabel", ui.loc("Menu_Brewing_Time").unwrap_or("Brewing Time:").to_owned());
        set(&mut commands, "InProgressDisplay/time", secs(j.ready_at - snow));
        set(&mut commands, "InProgressDisplay/yieldLabel", ui.loc("Menu_Yield").unwrap_or("Yield:").to_owned());
        set(&mut commands, "InProgressDisplay/yield", j.qty.to_string());
        set(&mut commands, "BrewingComplete/Label", ui.loc("Menu_Collect").unwrap_or("Collect").to_owned());
        show(&mut commands, "BrewingComplete/YieldText", false);
        // HL's own "{amount} Bottles" template.
        if let Some(e) = inst.get("BrewingComplete/YieldAmountAsBottles") {
            let t = ui.loc(if j.qty == 1 { "Menu_Bottles_Singular" } else { "Menu_Bottles" }).unwrap_or("{amount} Bottles").replace("{amount}", &j.qty.to_string());
            set_text(&mut commands, e, t);
        }
    }
    // Growing / grown pages (potting): the shown plant.
    if let Some(j) = focus.as_ref().filter(|j| j.kind == JobKind::Grow) {
        let desc = ui.loc(&format!("{}_desc", j.item)).or_else(|| ui.loc(&format!("{}_Desc", j.item))).unwrap_or("").to_owned();
        for page in ["ApplyItemsWidget", "GrownWidget"] {
            set(&mut commands, &format!("{page}/PlantNameText"), label(&ui, &j.item).to_uppercase());
            set(&mut commands, &format!("{page}/FactSheetText"), desc.clone());
        }
        set(&mut commands, "ApplyItemsWidget/GrowthTimeText", secs(j.ready_at - snow));
        set(&mut commands, "ApplyItemsWidget/yieldValue", j.qty.to_string());
        set(&mut commands, "GrownWidget/Label_1", ui.loc("Legend_HarvestByproduct").unwrap_or("Harvest").to_owned());
        set(&mut commands, "GrownWidget/YieldAmount", j.qty.to_string());
    }
    // Economy Stage C: HL's fertiliser button on the growing page, or HL's "no fertilisers" line. rc105: neither for a
    // lesson's class pot (the server refuses to fertilise it).
    if kind == StationKind::Potting {
        let have_fert = have(FERTILISER);
        let growing = fertilisable(focus.as_ref(), &jobs, snow);
        let list = inst.get("ApplyItemsWidget/FertilizerList_1");
        if let Some(e) = list {
            set_shown(&mut commands, e, have_fert > 0 && growing);
        }
        show(&mut commands, "ApplyItemsWidget/NoFertilizersText", have_fert == 0 && growing);
        match (have_fert > 0 && growing, st.fert, list) {
            (true, None, Some(list)) => {
                let holder = Node { margin: UiRect::top(px(8.0 * scale)), ..default() };
                if let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, FERTILISER_BUTTON, Some(list), Some(holder), scale, sf) {
                    set_opacity(&mut commands, h, 1.0);
                    if let Some(e) = b.get("NameText") {
                        set_text(&mut commands, e, label(&ui, FERTILISER));
                    }
                    if let Some(e) = b.get("DescriptionText") {
                        set_text(&mut commands, e, ui.loc("Fertiliser_desc").or_else(|| ui.loc("Fertiliser_Desc")).unwrap_or("").to_owned());
                    }
                    crate::hlui::vendor::bind_icon(&mut commands, &ui, &theme, &b, FERTILISER, have_fert, false);
                    if !std::env::var("OPENHL_FERTILISER_ICON").is_ok_and(|v| v.trim() == "0") {
                        st.fert_img = icon_image(&b);
                    }
                    if let Some(btn) = b.get("Icon/TheButton") {
                        commands.entity(btn).insert(FertilisePick);
                    }
                    st.fert = Some(h);
                }
            }
            (false, Some(h), _) => {
                commands.entity(h).despawn();
                st.fert = None;
                st.fert_img = None;
            }
            _ => {}
        }
        // RC60: bind HL's icon once it has loaded (`OPENHL_FERTILISER_ICON=0`: never set, RC59's grey square).
        if st.fert.is_some()
            && let Some(e) = st.fert_img
            && let Some(img) = ui.icon(FERTILISER)
        {
            set_image(&mut commands, e, img);
            st.fert_img = None;
        }
    }
}

/// Economy Stage C: a click on HL's fertiliser button.
fn fertilise_clicks(q: Query<&Interaction, (Changed<Interaction>, With<FertilisePick>)>, panel: Res<CraftPanel>, mut out: MessageWriter<GatherInput>) {
    let Some((station, StationKind::Potting)) = panel.open else { return };
    if q.iter().any(|i| matches!(i, Interaction::Pressed)) {
        out.write(GatherInput(GatherAction::Fertilise { station }));
    }
}

fn clicks(q: Query<(&Interaction, &Pick), Changed<Interaction>>, mut st: ResMut<Screen>, panel: Res<CraftPanel>, mut out: MessageWriter<GatherInput>) {
    let Some((station, kind)) = panel.open else { return };
    for (i, p) in &q {
        match i {
            Interaction::Hovered if st.selected.as_deref() != Some(p.0.as_str()) => st.selected = Some(p.0.clone()),
            Interaction::Pressed => {
                st.selected = Some(p.0.clone());
                out.write(GatherInput(match kind {
                    StationKind::Brewing => GatherAction::Brew { station, potion: p.0.clone() },
                    StationKind::Potting => GatherAction::Plant { station, seed: p.0.clone() },
                }));
            }
            _ => {}
        }
    }
}

/// `F` on the screen: take a finished brew / grown plant. Economy Stage C: `V` on the plot opens the Vivarium.
fn collect_key(keys: Res<ButtonInput<KeyCode>>, mut panel: ResMut<CraftPanel>, mut viv: Option<ResMut<super::vivarium_screen::VivariumScreen>>, mut out: MessageWriter<GatherInput>) {
    let Some((station, kind)) = panel.open else { return };
    if station == ROR_PLOT_STATION
        && keys.just_pressed(KeyCode::KeyV)
        && let Some(v) = viv.as_mut()
    {
        panel.set(None);
        v.open = true;
        return;
    }
    if keys.just_pressed(KeyCode::KeyF) {
        out.write(GatherInput(match kind {
            StationKind::Brewing => GatherAction::Collect { station },
            StationKind::Potting => GatherAction::HarvestPlant { station },
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((build, refresh, clicks, fertilise_clicks, collect_key).chain());
        s.initialize(&mut world).unwrap();
        assert_eq!(meter_pages(StationKind::Potting), ["ApplyItemsWidget", "GrownWidget"]);
        assert!((nurture_meter(2.0).state.x - 1.0).abs() < 1e-6);
    }

    const TABLE: u64 = 7;
    const NOW: i64 = 1_000;

    fn job(kind: JobKind, slot: &str, ready_at: i64) -> CraftJob {
        CraftJob { station: TABLE, kind, item: "Dittany_Byproduct".into(), qty: 6, started: NOW - 30, ready_at, left: -1, fertilised: false, slot: slot.into() }
    }

    fn skill(craft: Craft, points: u16) -> Vec<SkillInfo> {
        vec![SkillInfo { craft, points, cap: 100, mastered: points > 50, unlocked: points >= 60 }]
    }

    /// rc99: a greenhouse table has three pots, a fourth locked until Herbology 75 (rc98's server rule).
    #[test]
    fn herbology_75_opens_the_fourth_pot() {
        let p = StationKind::Potting;
        let three = [job(JobKind::Grow, "0", NOW + 20), job(JobKind::Grow, "1", NOW + 25), job(JobKind::Grow, "2", NOW + 30)];
        let at50 = slots(p, TABLE, &three, &skill(Craft::Herbology, 50), 3);
        assert_eq!(at50, vec![Slot::Busy(0), Slot::Busy(1), Slot::Busy(2), Slot::Locked(Craft::Herbology, 75)]);
        assert_eq!(page_for(&at50, &three, NOW), 1, "all open pots growing: the growing page");
        let at75 = slots(p, TABLE, &three, &skill(Craft::Herbology, 75), 3);
        assert_eq!(at75[3], Slot::Free);
        assert_eq!(page_for(&at75, &three, NOW), 0, "the fourth pot is free: the seed page");
        // Planted in the fourth (`pot:<id>:3`), then the skill drops: the plant still shows in its pot.
        let four = [three[0].clone(), three[1].clone(), three[2].clone(), job(JobKind::Grow, "3", NOW + 40)];
        assert_eq!(slots(p, TABLE, &four, &skill(Craft::Herbology, 75), 3)[3], Slot::Busy(3));
        assert_eq!(slots(p, TABLE, &four, &[], 3)[3], Slot::Busy(3));
        // No skills yet (before the sync lands): the base pots, the tier one locked.
        assert_eq!(slots(p, TABLE, &[], &[], 3), vec![Slot::Free, Slot::Free, Slot::Free, Slot::Locked(Craft::Herbology, 75)]);
    }

    /// rc99: a potion station has one cauldron, a second locked until Potioneering 100.
    #[test]
    fn potioneering_100_opens_the_second_cauldron() {
        let b = StationKind::Brewing;
        let one = [job(JobKind::Brew, "", NOW + 12)];
        let at99 = slots(b, TABLE, &one, &skill(Craft::Potioneering, 99), 1);
        assert_eq!(at99, vec![Slot::Busy(0), Slot::Locked(Craft::Potioneering, 100)]);
        assert_eq!(page_for(&at99, &one, NOW), 1);
        let at100 = slots(b, TABLE, &one, &skill(Craft::Potioneering, 100), 1);
        assert_eq!(at100, vec![Slot::Busy(0), Slot::Free]);
        assert_eq!(page_for(&at100, &one, NOW), 0, "a free cauldron: the recipe page, to start the second brew");
        // Both running (`brew:<id>` and `brew:<id>:2`), listed in either order.
        let two = [job(JobKind::Brew, "2", NOW + 5), job(JobKind::Brew, "", NOW + 12)];
        let s = slots(b, TABLE, &two, &skill(Craft::Potioneering, 100), 1);
        assert_eq!(s, vec![Slot::Busy(1), Slot::Busy(0)]);
        assert_eq!(page_for(&s, &two, NOW), 1);
        // A Herbology skill does nothing for a cauldron.
        assert_eq!(slots(b, TABLE, &[], &skill(Craft::Herbology, 100), 1)[1], Slot::Locked(Craft::Potioneering, 100));
    }

    /// The Room of Requirement plot: its rented pots, no tier slot.
    #[test]
    fn the_plot_has_no_tier_slot() {
        let p = StationKind::Potting;
        let s = slots(p, ROR_PLOT_STATION, &[job(JobKind::Grow, "4", NOW + 9)], &skill(Craft::Herbology, 100), 6);
        assert_eq!(s.len(), 6);
        assert_eq!(s[4], Slot::Busy(0));
        assert!(!s.iter().any(|x| matches!(x, Slot::Locked(..))));
        assert_eq!(slots(p, ROR_PLOT_STATION, &[], &[], 0), vec![]);
        assert_eq!(page_for(&[], &[], NOW), 0);
    }

    /// rc104: a lesson's class job (`pot:<id>:class`, `brew:<id>:class`) running alone shows its in-progress page though
    /// the student's own slots are free; beside the student's own job a free slot keeps the pick page; done wins.
    #[test]
    fn a_class_job_alone_shows_in_progress() {
        let class = shared::school::practical::CLASS_POT;
        for (kind, base, craft) in [(StationKind::Potting, 3, Craft::Herbology), (StationKind::Brewing, 1, Craft::Potioneering)] {
            let alone = [job(if kind == StationKind::Brewing { JobKind::Brew } else { JobKind::Grow }, class, NOW + 30)];
            let s = slots(kind, TABLE, &alone, &skill(craft, 100), base);
            assert!(s.contains(&Slot::Free), "{kind:?}: the student's own slots are free");
            assert_eq!(page_for(&s, &alone, NOW), 1, "{kind:?}: the class job's in-progress page");
            assert_eq!(focus(&alone, NOW).map(|j| j.slot.as_str()), Some(class));
            assert_eq!(page_for(&s, &alone, NOW + 30), 2, "{kind:?}: ready");
        }
        let both = [job(JobKind::Grow, class, NOW + 30), job(JobKind::Grow, "0", NOW + 90)];
        let s = slots(StationKind::Potting, TABLE, &both, &[], 3);
        assert_eq!(page_for(&s, &both, NOW), 0, "own pots free beside the class pot: the seed page");
    }

    /// rc104: the value / next-label spacer takes the row's free space and never closes the gap.
    #[test]
    fn the_row_spacer_spreads_and_keeps_a_gap() {
        let mut n = Node { width: px(0), flex_shrink: 0.0, ..default() };
        spread(&mut n, 1.5);
        assert_eq!((n.width, n.flex_basis, n.flex_grow, n.flex_shrink), (Val::Auto, px(0), 1.0, 0.0));
        assert_eq!(n.min_width, px(ROW_GAP * 1.5));
        assert!(SPREAD_SPACERS.iter().all(|p| p.ends_with("Spacer_64") || p.ends_with("Spacer_49") || p.ends_with("Spacer_75")));
    }

    /// rc104: an ingredient row's icon layers stay inside HL's icon box (inset by their padding), and the done pages'
    /// diamond is drawn at its 200 px slot, centred on it.
    #[test]
    fn ingredient_icons_and_the_done_diamond_fit_their_boxes() {
        let mut overlay = Node { min_width: px(128), min_height: px(128), ..default() };
        fill_box(&mut overlay);
        assert_eq!((overlay.min_width, overlay.width, overlay.height), (px(0), percent(100), percent(100)));
        let mut icon = Node { min_width: px(64), min_height: px(64), margin: UiRect::all(px(4)), ..default() };
        fill_inset(&mut icon);
        assert_eq!(icon.position_type, PositionType::Absolute);
        assert_eq!((icon.left, icon.top, icon.right, icon.bottom), (px(4), px(4), px(4), px(4)));
        assert_eq!((icon.min_width, icon.min_height, icon.width, icon.margin), (px(0), px(0), Val::Auto, UiRect::DEFAULT));
        let (k, t) = diamond_fit(1.0);
        assert!((DIAMOND * k - DIAMOND_SLOT).abs() < 1e-3, "drawn at the slot's size");
        // Scaled about its centre (256 px in), the box's centre lands on the slot's centre (100 px in).
        assert!((DIAMOND / 2.0 + t - DIAMOND_SLOT / 2.0).abs() < 1e-3);
        assert!((diamond_fit(1.5).1 - 1.5 * t).abs() < 1e-3, "translation in logical px");
    }

    /// rc105: HL's ingredient counts: green with enough carried, red when short.
    #[test]
    fn a_short_ingredient_count_is_red() {
        assert_eq!(count_tag(0, 1), "UI.BaseColors.Red");
        assert_eq!(count_tag(2, 3), "UI.BaseColors.Red");
        assert_eq!(count_tag(1, 1), "UI.BaseColors.Green");
        assert_eq!(count_tag(8, 1), "UI.BaseColors.Green");
    }

    /// rc105: no fertiliser line for a lesson's class pot (shown, or the only pot growing); the student's own pots keep it.
    #[test]
    fn a_class_pot_offers_no_fertiliser() {
        let class = shared::school::practical::CLASS_POT;
        let alone = [job(JobKind::Grow, class, NOW + 30)];
        assert!(!fertilisable(focus(&alone, NOW), &alone, NOW), "the class pot alone");
        let both = [job(JobKind::Grow, class, NOW + 30), job(JobKind::Grow, "0", NOW + 90)];
        assert!(!fertilisable(focus(&both, NOW), &both, NOW), "the page shows the class pot");
        let own_first = [job(JobKind::Grow, class, NOW + 90), job(JobKind::Grow, "0", NOW + 30)];
        assert!(fertilisable(focus(&own_first, NOW), &own_first, NOW), "the page shows an own pot");
        let mut done = own_first.clone();
        done[1].fertilised = true;
        assert!(!fertilisable(focus(&done, NOW), &done, NOW), "the own pot is already fertilised");
    }

    /// rc105: HL's bracket halves fill the bar (each overlapping the other), so the brackets centre on the slots, and
    /// the most slots a station reaches (four pots at Herbology 75 and a lesson's class pot) fit between the rings.
    #[test]
    fn five_bar_slots_fit_between_the_brackets() {
        assert!((2.0 * BRACKET_HALF - 2.0 * BRACKET_OVERLAP - BAR_INSIDE).abs() < 1e-3, "the halves fill the row");
        let class = shared::school::practical::CLASS_POT;
        let full = [job(JobKind::Grow, "0", NOW + 600), job(JobKind::Grow, "1", NOW + 600), job(JobKind::Grow, "2", NOW + 600), job(JobKind::Grow, "3", NOW + 600), job(JobKind::Grow, class, NOW + 30)];
        let most = slots(StationKind::Potting, TABLE, &full, &skill(Craft::Herbology, 100), 3);
        assert_eq!(most.len(), 5);
        assert_eq!(slots(StationKind::Brewing, TABLE, &[job(JobKind::Brew, "", NOW + 9), job(JobKind::Brew, "2", NOW + 9), job(JobKind::Brew, class, NOW + 9)], &skill(Craft::Potioneering, 100), 1).len(), 3);
        // The widest captions ("10M 00S (3)", a locked "HERBOLOGY 75") at half an em a letter (HL's header font
        // measures ~0.43 em in the 1080p captures).
        let w = |s: &str| (s.chars().count() as f32 * BAR_FONT * 0.5).max(BAR_ICON);
        let row = 4.0 * w("10M 00S (3)") + w("HERBOLOGY 75") + 4.0 * BAR_GAP;
        assert!(row <= BAR_ROOM, "five slots take {row} of {BAR_ROOM} px");
    }

    /// A finished job wins the page; the one shown is the one `F` takes (the server's first ready slot), and the
    /// countdown never goes below zero.
    #[test]
    fn the_done_page_shows_what_f_takes() {
        let two = [job(JobKind::Brew, "2", NOW - 50), job(JobKind::Brew, "", NOW - 1)];
        let s = slots(StationKind::Brewing, TABLE, &two, &skill(Craft::Potioneering, 100), 1);
        assert_eq!(page_for(&s, &two, NOW), 2);
        assert_eq!(focus(&two, NOW).map(|j| j.slot.as_str()), Some(""), "cauldron 1 first, as `Collect` takes it");
        let running = [job(JobKind::Brew, "", NOW + 40), job(JobKind::Brew, "2", NOW + 8)];
        assert_eq!(focus(&running, NOW).map(|j| j.slot.as_str()), Some("2"), "nothing done: the soonest");
        assert_eq!(secs(-5), "0s");
        assert_eq!(secs(-500), "0s");
        assert_eq!(secs(605), "10m 05s");
    }
}
