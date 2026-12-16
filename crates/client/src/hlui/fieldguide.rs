//! HL's Field Guide shell (`UI_BP_FieldGuide`), which is also HL's pause menu: `Esc` in game
//! (no other screen open) opens it on HL's index page (`UI_BP_FG_Index`): the house crest, the
//! Combat Level badge and HL's round page buttons (`UI_BP_FieldGuideButton_*`). A button, or a
//! tab of HL's nav bar (`UI_BP_NavBarButton`s in `navBar`) on a page, opens one of our existing
//! HL screens as that page:
//!
//! | Page | HL button / tab | Our screen |
//! |---|---|---|
//! | Gear | `GearButton` / `btn_Character` | [`super::inventory`] (slots) |
//! | Inventory | `InventoryButton` / `btn_Inventory` | [`super::inventory`] (items) |
//! | Collections | `CollectionsButton` / `btn_Collections` | [`super::collections`] |
//! | Map | `MapButton` / `btn_Map` | [`super::map`] (`floo::map_ui::MapState`) |
//! | Quests | `QuestsButton` / `btn_Missions` | the journal ([`super::journal`]; the timetable stays on `[`) |
//! | Settings | `SettingsButton` / `btn_Settings` | [`super::settings`] (opens on Save/Load and Exit) |
//! | Owl Post | `OwlMailButton` / `btn_Mail` | [`super::owlpost`] (economy Stage D; hidden with `OPENHL_OWLPOST=0`) |
//!
//! Talents and Challenges stay hidden: we have no system behind them. On a page the
//! shell shows only HL's nav bar (above the page); the page's own `Esc` closes it and the shell
//! falls back to the index; `Esc` on the index closes the Field Guide. The hotkeys (`I`, `L`,
//! `M`, `[`) still open their screens directly, without the shell.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, bind_legend, desired_size, keys_ready, set_image, set_shown, set_text, spawn_widget};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::ui_theme::UiTheme;

pub const FIELD_GUIDE: &str = "UI_BP_FieldGuide";
pub const LEGEND_ITEM: &str = "UI_BP_LegendItem";

/// The shell's z: under the pages on the index (they never show together), above them on a page
/// (only the nav bar is visible then).
const Z_INDEX_PAGE: i32 = 440;
const Z_NAV: i32 = 700;
/// A little past HL's `IntroAnimation` (1.25 s).
const INTRO_S: f32 = 1.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum FgPage {
    #[default]
    Index,
    Gear,
    Inventory,
    Collections,
    Map,
    Quests,
    Settings,
    OwlPost,
    /// The character's family and attribute points (`crate::school::attributes`), behind HL's Talents button.
    Attributes,
}

impl FgPage {
    pub const PAGES: [FgPage; 8] = [FgPage::Gear, FgPage::Inventory, FgPage::Collections, FgPage::Map, FgPage::Quests, FgPage::Settings, FgPage::OwlPost, FgPage::Attributes];

    /// HL's index button (in `UI_BP_FG_Index`) and nav-bar tab (in `UI_BP_FieldGuide`).
    pub fn widgets(self) -> (&'static str, &'static str) {
        match self {
            FgPage::Index => ("", ""),
            FgPage::Gear => ("GearButton", "btn_Character"),
            FgPage::Inventory => ("InventoryButton", "btn_Inventory"),
            FgPage::Collections => ("CollectionsButton", "btn_Collections"),
            FgPage::Map => ("MapButton", "btn_Map"),
            FgPage::Quests => ("QuestsButton", "btn_Missions"),
            FgPage::Settings => ("SettingsButton", "btn_Settings"),
            FgPage::OwlPost => ("OwlMailButton", "btn_Mail"),
            FgPage::Attributes => ("TalentsButton", "btn_Talents"),
        }
    }

    /// HL's label (string key, English fallback).
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            FgPage::Index => ("", ""),
            FgPage::Gear => ("Menu_Gear", "Gear"),
            FgPage::Inventory => ("Menu_Inventory", "Inventory"),
            FgPage::Collections => ("Menu_Collections", "Collections"),
            FgPage::Map => ("Menu_Map", "Map"),
            FgPage::Quests => ("Menu_Quests", "Quests"),
            FgPage::Settings => ("Menu_Settings", "Settings"),
            FgPage::OwlPost => ("SettingsControl_UMGOwlMailScreenToggle", "Owl Post"),
            FgPage::Attributes => ("", "Attributes"),
        }
    }

    /// The pages this client shows (`OPENHL_OWLPOST=0`: no Owl Post button, as before Stage D).
    pub fn shown(self) -> bool {
        self != FgPage::OwlPost || owl_post_on()
    }
}

/// `OPENHL_OWLPOST=0` on the client hides the Owl Post button (the server's own escape refuses mail).
fn owl_post_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_OWLPOST"))
}

/// HL's index buttons and nav tabs we have nothing behind.
const HIDDEN_BUTTONS: [&str; 1] = ["ActionsButton"];
const HIDDEN_TABS: [&str; 1] = ["btn_Actions"];

#[derive(Resource, Default)]
pub struct HlFieldGuide {
    pub open: bool,
    pub page: FgPage,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    built_scale: f32,
    key: u64,
    /// The house whose crest the index shows (requested / drawn).
    crest: Option<String>,
    /// Seconds since the shell was built (HL's `IntroAnimation` keys every index button's
    /// visibility, so ours are re-applied until it has finished).
    age: f32,
}

impl HlFieldGuide {
    /// Open on the index (uipreview).
    pub fn opened() -> Self {
        Self { open: true, ..default() }
    }
}

/// uipreview `fgpage:<Page>`: switches the open Field Guide to a page, as a click would.
pub fn preview_page(world: &mut World, name: &str) {
    let page = FgPage::PAGES.into_iter().chain([FgPage::Index]).find(|p| format!("{p:?}") == name).unwrap_or(FgPage::Index);
    let mut state = bevy::ecs::system::SystemState::<(ResMut<HlFieldGuide>, Pages)>::new(world);
    let Ok((mut fg, mut pages)) = state.get_mut(world) else { return };
    pages.close(fg.page);
    pages.open_page(page);
    fg.page = page;
    state.apply(world);
}

#[derive(Component, Clone, Copy, Debug)]
struct FgAct(FgPage);

/// The other screens' open flags, read and written as one param.
#[derive(bevy::ecs::system::SystemParam)]
struct Pages<'w> {
    inv: Option<ResMut<'w, super::inventory::HlInventoryUi>>,
    col: Option<ResMut<'w, super::collections::HlCollectionsUi>>,
    map: Option<ResMut<'w, crate::floo::map_ui::MapState>>,
    school: Option<ResMut<'w, crate::school::ui::SchoolUi>>,
    settings: Option<ResMut<'w, super::settings::HlSettingsUi>>,
    journal: Option<ResMut<'w, super::journal::HlJournal>>,
    owl: Option<ResMut<'w, super::owlpost::MailView>>,
    attrs: Option<ResMut<'w, crate::school::attributes::AttributesUi>>,
}

impl Pages<'_> {
    fn is_open(&self, p: FgPage) -> bool {
        match p {
            FgPage::Index => false,
            FgPage::Gear => self.inv.as_ref().is_some_and(|i| i.open && !i.items),
            FgPage::Inventory => self.inv.as_ref().is_some_and(|i| i.open && i.items),
            FgPage::Collections => self.col.as_ref().is_some_and(|c| c.open),
            FgPage::Map => self.map.as_ref().is_some_and(|m| m.open),
            FgPage::Quests => self.journal.as_ref().is_some_and(|j| j.open) || self.school.as_ref().is_some_and(|s| s.show_timetable),
            FgPage::Settings => self.settings.as_ref().is_some_and(|s| s.open),
            FgPage::OwlPost => self.owl.as_ref().is_some_and(|o| o.open),
            FgPage::Attributes => self.attrs.as_ref().is_some_and(|a| a.open),
        }
    }

    fn open_page(&mut self, p: FgPage) {
        match p {
            FgPage::Index => {}
            FgPage::Gear | FgPage::Inventory => {
                if let Some(i) = self.inv.as_deref_mut() {
                    i.open = true;
                    i.items = p == FgPage::Inventory;
                    i.slot = None;
                    i.selected = None;
                }
            }
            FgPage::Collections => {
                if let Some(c) = self.col.as_deref_mut() {
                    c.open = true;
                    c.selected = None;
                }
            }
            FgPage::Map => {
                if let Some(m) = self.map.as_deref_mut() {
                    m.open = true;
                }
            }
            FgPage::Quests => {
                // The journal (docs/design/rp-loop.md); the timetable when there is no journal.
                if let Some(j) = self.journal.as_deref_mut() {
                    j.open = true;
                } else if let Some(s) = self.school.as_deref_mut() {
                    s.show_timetable = true;
                }
            }
            FgPage::Settings => {
                if let Some(s) = self.settings.as_deref_mut() {
                    s.open = true;
                    s.page = 0;
                }
            }
            FgPage::OwlPost => {
                if let Some(o) = self.owl.as_deref_mut() {
                    super::owlpost::open(o);
                }
            }
            FgPage::Attributes => {
                if let Some(a) = self.attrs.as_deref_mut() {
                    a.open = true;
                }
            }
        }
    }

    fn close(&mut self, p: FgPage) {
        match p {
            FgPage::Index => {}
            FgPage::Gear | FgPage::Inventory => {
                if let Some(i) = self.inv.as_deref_mut() {
                    i.open = false;
                }
            }
            FgPage::Collections => {
                if let Some(c) = self.col.as_deref_mut() {
                    c.open = false;
                }
            }
            FgPage::Map => {
                if let Some(m) = self.map.as_deref_mut() {
                    m.open = false;
                }
            }
            FgPage::Quests => {
                if let Some(j) = self.journal.as_deref_mut() {
                    j.open = false;
                }
                if let Some(s) = self.school.as_deref_mut() {
                    s.show_timetable = false;
                }
            }
            FgPage::Settings => {
                if let Some(s) = self.settings.as_deref_mut() {
                    s.open = false;
                }
            }
            FgPage::OwlPost => {
                if let Some(o) = self.owl.as_deref_mut() {
                    o.open = false;
                }
            }
            FgPage::Attributes => {
                if let Some(a) = self.attrs.as_deref_mut() {
                    a.open = false;
                }
            }
        }
    }
}

pub fn register(app: &mut App) {
    app.init_resource::<HlFieldGuide>().add_systems(Update, (debug_script, toggle, build, refresh, clicks, hovers).chain().run_if(in_game));
}

/// The Field Guide and settings (and so the pause menu's Exit buttons) run in any game. In the
/// launcher's app (it has a `GameState`): an armed online session (`net::NetSet`'s condition there)
/// or offline play (`GameState::InGame`). Elsewhere (`openhl play`, uipreview) always, as `NetSet`.
pub fn in_game(net: Option<Res<crate::net::NetSettings>>, state: Option<Res<State<crate::launcher::GameState>>>) -> bool {
    match state {
        None => true,
        Some(s) => net.is_some() || *s.get() == crate::launcher::GameState::InGame,
    }
}

/// `OPENHL_UI_FIELDGUIDE_SCRIPT="30:Index,36:Gear,42:Settings,48:close,60:tomenu"` (testing without key
/// input): seconds after the local player first exists -> open the Field Guide on that page
/// (`Index` = HL's pause), `close` it, or `tomenu` (Exit to Main Menu, launcher app only).
fn debug_script(world: &mut World, mut state: Local<Option<(Vec<(f32, String)>, Option<f32>)>>) {
    let st = state.get_or_insert_with(|| {
        let steps = std::env::var("OPENHL_UI_FIELDGUIDE_SCRIPT").unwrap_or_default();
        let steps = steps.split(',').filter_map(|s| s.split_once(':')).filter_map(|(t, p)| Some((t.trim().parse::<f32>().ok()?, p.trim().to_owned()))).collect();
        (steps, None)
    });
    if st.0.is_empty() {
        return;
    }
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if st.1.is_none() {
        let mut q = world.query_filtered::<(), With<LocalPlayer>>();
        if q.iter(world).next().is_none() {
            return;
        }
        st.1 = Some(now);
    }
    let t = now - st.1.unwrap_or(now);
    while st.0.first().is_some_and(|(at, _)| t >= *at) {
        let (_, page) = st.0.remove(0);
        info!("fieldguide: script {page} at {t:.1}s");
        if page == "tomenu" {
            // As HL's Exit to Main Menu button does (`settings::SAct::ExitToMenu`).
            if world.contains_resource::<Messages<crate::launcher::ExitToMenu>>() {
                world.write_message(crate::launcher::ExitToMenu);
            }
            if let Some(mut fg) = world.get_resource_mut::<HlFieldGuide>() {
                fg.open = false;
            }
        } else if page == "close" {
            preview_page(world, "Index");
            if let Some(mut fg) = world.get_resource_mut::<HlFieldGuide>() {
                fg.open = false;
            }
            if let Some(mut b) = world.get_resource_mut::<InputBlocked>() {
                b.0 = false;
            }
        } else {
            if let Some(mut fg) = world.get_resource_mut::<HlFieldGuide>() {
                fg.open = true;
            }
            preview_page(world, &page);
        }
    }
}

/// Opens / closes the shell and keeps its page in step with the screens it opened.
fn toggle(
    keys: Res<ButtonInput<KeyCode>>,
    mut fg: ResMut<HlFieldGuide>,
    mut pages: Pages,
    mut blocked: ResMut<InputBlocked>,
    mut was_blocked: Local<bool>,
    failure: Option<Res<crate::net::NetFailure>>,
    game: Option<Res<State<crate::launcher::GameState>>>,
    mut ui: ResMut<HlUi>,
) {
    // Leaving the game (Exit to Main Menu, a disconnect): close, and its pages with it.
    if fg.open && game.as_ref().is_some_and(|g| *g.get() != crate::launcher::GameState::InGame) {
        pages.close(fg.page);
        fg.open = false;
        fg.page = FgPage::Index;
        return;
    }
    let esc = keys.just_pressed(KeyCode::Escape);
    if !fg.open {
        // Only when no other screen took `Esc` this frame or the last (they close on it), and
        // not over the connection-failure panel (its `Esc` quits).
        if esc && !*was_blocked && !blocked.0 && failure.is_none() {
            fg.open = true;
            fg.page = FgPage::Index;
            blocked.0 = true;
        }
    } else if fg.page == FgPage::Index {
        if esc {
            fg.open = false;
            blocked.0 = false;
        } else if let Some(p) = FgPage::PAGES.into_iter().find(|p| pages.is_open(*p)) {
            // A hotkey opened a screen over the index: that is the page now.
            fg.page = p;
        }
    } else if fg.page == FgPage::Quests && esc {
        // The timetable has no `Esc` of its own.
        pages.close(FgPage::Quests);
        fg.page = FgPage::Index;
    } else if !pages.is_open(fg.page) {
        // The page closed itself (its own `Esc` / close button): back to the index.
        fg.page = FgPage::PAGES.into_iter().find(|p| pages.is_open(*p)).unwrap_or(FgPage::Index);
    }
    if fg.open {
        // The pages release input when they close; the shell still holds it.
        blocked.0 = true;
        ui.request(FIELD_GUIDE);
        ui.request(LEGEND_ITEM);
    }
    *was_blocked = blocked.0;
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, mut fg: ResMut<HlFieldGuide>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, sf) = window_scale(&ui, &win);
    if !fg.open || (fg.inst.is_some() && (scale - fg.built_scale).abs() > 0.01) {
        if let Some(r) = fg.root.take() {
            commands.entity(r).despawn();
        }
        fg.inst = None;
        if !fg.open {
            return;
        }
    }
    if fg.inst.is_some() || !theme.settled() || ui.ready(FIELD_GUIDE).is_none() || ui.ready(LEGEND_ITEM).is_none() || !keys_ready(&mut ui, &["Esc", "Mouse_LeftClick"]) {
        return;
    }
    let root = commands
        .spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(Z_INDEX_PAGE), Name::new("HL field guide")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, FIELD_GUIDE, Some(root), None, scale, sf) else { return };
    let ix = |n: &str| inst.get(&format!("FG_IndexPage/{n}"));
    // Index: our pages' buttons, labelled with HL's strings.
    for p in FgPage::PAGES {
        let (button, tab) = p.widgets();
        if !p.shown() {
            for n in [ix(button), inst.get(tab)].into_iter().flatten() {
                set_shown(&mut commands, n, false);
            }
            continue;
        }
        let (key, fallback) = p.label();
        let label = ui.loc(key).unwrap_or(fallback).to_owned();
        if let Some(e) = ix(button) {
            set_shown(&mut commands, e, true);
        }
        if let Some(e) = ix(&format!("{button}/TheButton")) {
            commands.entity(e).insert(FgAct(p));
        }
        if let Some(e) = ix(&format!("{button}/CategoryLabel")) {
            set_text(&mut commands, e, label.clone());
        }
        for hide in ["MapNotAvailableLabel", "TutorialHighlight", "marker", "magicParticles"] {
            if let Some(e) = ix(&format!("{button}/{hide}")) {
                set_shown(&mut commands, e, false);
            }
        }
        if let Some(e) = inst.get(&format!("{tab}/TheButton")) {
            commands.entity(e).insert(FgAct(p));
        }
        if let Some(e) = inst.get(&format!("{tab}/TheText")) {
            set_text(&mut commands, e, label);
        }
        if let Some(e) = inst.get(&format!("{tab}/newIndicator")) {
            set_shown(&mut commands, e, false);
        }
    }
    for n in HIDDEN_BUTTONS.iter().chain(["AvailableAssignments", "TutorialOverlay"].iter()) {
        if let Some(e) = ix(n) {
            set_shown(&mut commands, e, false);
        }
    }
    for n in HIDDEN_TABS {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, false);
        }
    }
    // The bumper glyphs (Q / E on a pad's shoulder buttons) have no binding of ours.
    for n in ["leftBumper", "rightBumper", "NavBarLeftButton", "NavBarRightButton", "backgroundHide"] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, false);
        }
    }
    // Legend: select, exit.
    if let Some(panel) = inst.get("legend/ParentLegendPanel") {
        let select = ui.loc("Legend_Select").unwrap_or("Select").to_owned();
        let exit = ui.loc("Legend_ExitFieldGuide").unwrap_or("Exit Field Guide").to_owned();
        let size = desired_size(&ui, LEGEND_ITEM);
        for (keys, label) in [(&["Mouse_LeftClick"][..], select), (&["Esc"][..], exit)] {
            let node = Node { margin: UiRect::horizontal(px(12.0 * scale)), min_height: px(size.y.max(40.0) * scale), ..default() };
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(node), scale, sf) {
                bind_legend(&mut commands, &ui, &l, keys, &label, scale);
            }
        }
    }
    if let Some(e) = inst.get("legend/CategoryLabel") {
        set_shown(&mut commands, e, false);
    }
    fg.root = Some(root);
    fg.inst = Some((holder, inst));
    fg.built_scale = scale;
    fg.key = 0;
    fg.crest = None;
    fg.age = 0.0;
    commands.entity(holder).queue(|mut ew: EntityWorldMut| {
        let Some(inst) = ew.get::<HlInstance>().cloned() else { return };
        if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
            p.play(&inst, "fadeScrim", false);
            p.play(&inst, "FG_IndexPage/IntroAnimation", false);
        }
    });
}

/// HL's house crest material for the index (`MI_UI_HouseCrest_<House>`).
fn crest_path(house: shared::appearance::House) -> String {
    format!("/Game/UI/FX/MI_UI_HouseCrest_{house:?}")
}

fn refresh(
    mut commands: Commands,
    mut fg: ResMut<HlFieldGuide>,
    mut ui: ResMut<HlUi>,
    school: Option<Res<crate::school::SchoolView>>,
    me: Query<&shared::appearance::Appearance, With<LocalPlayer>>,
    mut roots: Query<&mut GlobalZIndex>,
    mut players: Query<&mut HlAnimPlayer>,
    time: Res<Time<Real>>,
) {
    let Some((holder, inst)) = fg.inst.clone() else { return };
    let level = school.as_ref().and_then(|s| s.sync.as_ref()).map(|s| s.combat_level);
    // Until HL's intro animation is over (1.25 s), keep our hidden parts hidden.
    if fg.age < INTRO_S {
        fg.age += time.delta_secs();
        let mut hide: Vec<String> = HIDDEN_BUTTONS.iter().chain(["AvailableAssignments", "TutorialOverlay"].iter()).map(|n| format!("FG_IndexPage/{n}")).collect();
        for p in FgPage::PAGES {
            let (button, _) = p.widgets();
            hide.extend(["newIndicator", "AvailableAssignments", "TutorialHighlight", "MapNotAvailableLabel", "marker", "magicParticles"].iter().map(|n| format!("FG_IndexPage/{button}/{n}")));
        }
        if level.is_none() {
            hide.push("FG_IndexPage/playerLevelBorder".into());
        }
        for n in &hide {
            if let Some(e) = inst.get(n) {
                set_shown(&mut commands, e, false);
            }
        }
    }
    // The crest of the player's house (HL's index shows it behind the buttons).
    let crest = me.single().ok().map(|a| crest_path(a.house));
    if let Some(c) = &crest {
        ui.request_images([c.as_str()]);
    }
    let crest_img = crest.as_deref().and_then(|c| ui.image(c));
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (fg.page, crest_img.is_some(), level, ui.loc.is_some()).hash(&mut h);
        h.finish()
    };
    if key == fg.key {
        return;
    }
    let was_index = fg.key == 0 || fg.page == FgPage::Index;
    fg.key = key;
    let index = fg.page == FgPage::Index;
    if let Some(root) = fg.root
        && let Ok(mut z) = roots.get_mut(root)
    {
        z.0 = if index { Z_INDEX_PAGE } else { Z_NAV };
    }
    // Index page vs nav bar over a page.
    for (n, on) in [("backgroundDim", index), ("ScaleBox_0", index), ("legend", index), ("navBar", !index)] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, on);
        }
    }
    for p in FgPage::PAGES {
        let (_, tab) = p.widgets();
        let on = p == fg.page;
        for n in ["highlight", "highlightBack"] {
            if let Some(e) = inst.get(&format!("{tab}/{n}")) {
                set_shown(&mut commands, e, on);
            }
        }
        if let Some(e) = inst.get(&format!("{tab}/TheText")) {
            super::build::set_tint(&mut commands, e, if on { Color::WHITE } else { Color::srgb(0.55, 0.55, 0.55) });
        }
    }
    if !index && was_index
        && let Ok(mut p) = players.get_mut(holder)
    {
        let (_, tab) = fg.page.widgets();
        p.play(&inst, &format!("{tab}/showHighlight"), false);
    }
    // Crest + Combat Level badge.
    if let (Some(img), Some(e)) = (crest_img, inst.get("FG_IndexPage/crestParallax")) {
        set_shown(&mut commands, e, true);
        if let Some(c) = inst.get("FG_IndexPage/crestParallax/Content").or_else(|| first_image_under(&inst, "FG_IndexPage/crestParallax/")) {
            set_image(&mut commands, c, img.0);
        }
    }
    if let Some(l) = level {
        if let Some(e) = inst.get("FG_IndexPage/playerLevelBorder") {
            set_shown(&mut commands, e, true);
        }
        if let Some(e) = inst.get("FG_IndexPage/playerLevelText") {
            set_text(&mut commands, e, l.to_string());
        }
        if let Some(e) = inst.get("FG_IndexPage/LevelTitle") {
            set_text(&mut commands, e, ui.loc("CombatLevel").unwrap_or("Combat Level").to_owned());
        }
        // The radial XP fill is a native material parameter; its tutorial frame is not ours.
        for n in ["XPFill_Image", "TUT_PlayerLevel"] {
            if let Some(e) = inst.get(&format!("FG_IndexPage/{n}")) {
                set_shown(&mut commands, e, false);
            }
        }
    }
}

/// The first image widget nested under `prefix` (a parallax widget's named-slot content).
fn first_image_under(inst: &HlInstance, prefix: &str) -> Option<Entity> {
    let mut v: Vec<(&String, &Entity)> = inst.names.iter().filter(|(k, _)| k.starts_with(prefix)).collect();
    v.sort_by_key(|(k, _)| k.len());
    v.first().map(|(_, e)| **e)
}

fn clicks(q: Query<(&Interaction, &FgAct), Changed<Interaction>>, mut fg: ResMut<HlFieldGuide>, mut pages: Pages) {
    for (i, act) in &q {
        if *i != Interaction::Pressed || !fg.open {
            continue;
        }
        let p = act.0;
        if p == fg.page {
            continue;
        }
        pages.close(fg.page);
        pages.open_page(p);
        fg.page = p;
    }
}

/// HL's highlight on the index buttons under the cursor.
fn hovers(q: Query<(&Interaction, &FgAct), Changed<Interaction>>, fg: Res<HlFieldGuide>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = fg.inst.as_ref() else { return };
    if fg.page != FgPage::Index {
        return;
    }
    let Ok(mut p) = players.get_mut(*holder) else { return };
    for (i, act) in &q {
        let (button, _) = act.0.widgets();
        match i {
            Interaction::Hovered => {
                p.play(inst, &format!("FG_IndexPage/{button}/ShowHighlight"), false);
            }
            Interaction::None => {
                p.play(inst, &format!("FG_IndexPage/{button}/HideHighlight"), false);
            }
            _ => {}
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
        s.add_systems((debug_script, toggle, build, refresh, clicks, hovers).chain());
        s.initialize(&mut world).unwrap();
    }

    /// Esc opens the index; a screen opened over it becomes the page; the screen closing
    /// returns to the index (input stays held); Esc on the index closes.
    #[test]
    fn page_follows_screens() {
        let mut world = World::new();
        world.init_resource::<ButtonInput<KeyCode>>();
        world.init_resource::<InputBlocked>();
        world.init_resource::<HlUi>();
        world.init_resource::<HlFieldGuide>();
        world.init_resource::<super::super::inventory::HlInventoryUi>();
        let mut s = Schedule::default();
        s.add_systems(toggle);
        s.run(&mut world);
        world.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        s.run(&mut world);
        assert!(world.resource::<HlFieldGuide>().open);
        assert_eq!(world.resource::<HlFieldGuide>().page, FgPage::Index);
        world.resource_mut::<ButtonInput<KeyCode>>().reset_all();
        world.resource_mut::<super::super::inventory::HlInventoryUi>().open = true;
        s.run(&mut world);
        assert_eq!(world.resource::<HlFieldGuide>().page, FgPage::Gear);
        world.resource_mut::<super::super::inventory::HlInventoryUi>().open = false;
        world.resource_mut::<InputBlocked>().0 = false;
        s.run(&mut world);
        assert_eq!(world.resource::<HlFieldGuide>().page, FgPage::Index);
        assert!(world.resource::<InputBlocked>().0);
        world.resource_mut::<ButtonInput<KeyCode>>().press(KeyCode::Escape);
        s.run(&mut world);
        assert!(!world.resource::<HlFieldGuide>().open);
        assert!(!world.resource::<InputBlocked>().0);
    }
}
