//! HL's own conjuration HUD (`UI_BP_ConjurationHUD`) for decorating your Room (ror-decor pass).
//!
//! Opens when you cast Conjuration inside your Room of Requirement (as in HL), or with `/decor`.
//! Two pages:
//! - **Conjure**: HL's decor categories (`Q` / `E`), their kinds on HL's item bar (`←` / `→`, eight at a
//!   time; a kind whose recipe you neither know nor carry shows HL's lock), its Moonstone (and the
//!   recipe card it will use) in HL's ingredient notes. `R` style, `T` colour (HL's Colovaria, where
//!   the object allows), `F` conjure in the nearest free HL place, `G` conjure where you stand.
//! - **Room** (`Tab`): your objects, nearest first. `R` / `T` restyle and recolour the selected one,
//!   `G` moves it where you stand, `X` vanishes it (part of its Moonstone comes back).
//! - **Transform** (`Tab` again; ror-shell): HL's Transform All. HL's Room styles on the item bar (the
//!   hub floor's icons), `←` / `→` pick one, `F` transforms the whole Room (and its lighting identity).
//!
//! Every action is a `shared::ror::RorRequest` (the same as the chat commands); the server's refusals
//! show in HL's error box. `OPENHL_ROR_HUD=0`: no HUD (chat commands only).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::ror::{COLOURS, DecorItem, Place, RorRequest, SHELL_UID};

use super::data::{DecorCatalog, DecorKind};
use super::{RorCatalogView, RorView};
use crate::camera::{InputBlocked, LocalPlayer};
use crate::hlui::HlUi;
use crate::hlui::anim::HlAnimPlayer;
use crate::hlui::build::{HlInstance, bind_legend, keys_ready, set_image, set_shown, set_text, spawn_widget};
use crate::inventory::PlayerInventory;
use crate::ui_theme::UiTheme;

pub const HUD: &str = "UI_BP_ConjurationHUD";
const LEGEND_ITEM: &str = "UI_BP_LegendItem";
/// HL's item bar shows seven: its `ItemsScrollBox` viewport is 730 design px and each
/// `UI_BP_ConjurationItem` lays out 100 + 2 × 2 px (7 × 104 = 728); the eighth widget is the scroll's
/// spare (RC61 decor gate: shown, it touched HL's right bracket). `OPENHL_ROR_BAR8=1`: eight.
pub const BAR_SLOTS: usize = 8;

/// Kinds per bar page.
pub fn bar() -> usize {
    if std::env::var("OPENHL_ROR_BAR8").is_ok_and(|v| v.trim() == "1") { BAR_SLOTS } else { 7 }
}
const KEYS: [&str; 9] = ["Q", "E", "F", "G", "R", "T", "X", "Tab", "Esc"];

static OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn hud_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_HUD")
}

/// Opens the HUD on the next frame (`/decor`, bot steps).
pub fn open() {
    OPEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Page {
    #[default]
    Conjure,
    Room,
    /// HL's Transform All (ror-shell).
    Transform,
}

#[derive(Resource, Default)]
pub struct DecorHud {
    pub open: bool,
    pub page: Page,
    /// HL decor category, kind within it, the next conjuring's style and colour.
    pub cat: usize,
    pub sel: usize,
    pub variant: u8,
    pub colour: u8,
    /// The selected object on the Room page (index into the nearest-first list).
    pub obj: usize,
    /// The style picked on the Transform page.
    pub style: u8,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    key: u64,
    built_scale: f32,
    error_at: f32,
}

#[derive(Component)]
struct HudRoot;

pub(super) fn register(app: &mut App) {
    app.init_resource::<DecorHud>().add_systems(Update, (keys, build, refresh, error_box).chain().in_set(crate::net::NetSet));
}

/// The kinds of category `cat` (clamped).
pub fn kinds_of(c: &DecorCatalog, cat: usize) -> (String, Vec<&DecorKind>) {
    let mut by = c.by_category();
    if by.is_empty() {
        return (String::new(), vec![]);
    }
    let i = cat.min(by.len() - 1);
    let (name, v) = by.swap_remove(i);
    (name.to_owned(), v)
}

/// The first kind shown on the bar for selection `sel` (the bar scrolls by whole pages).
pub fn bar_start(sel: usize) -> usize {
    sel / bar() * bar()
}

/// Your objects, nearest to `feet` first (the Room's style, [`SHELL_UID`], isn't one).
pub fn nearest_first(items: &[DecorItem], feet: Vec3) -> Vec<&DecorItem> {
    let mut v: Vec<&DecorItem> = items.iter().filter(|d| d.uid != SHELL_UID).collect();
    v.sort_by(|a, b| a.pos.distance_squared(feet).total_cmp(&b.pos.distance_squared(feet)).then(a.uid.cmp(&b.uid)));
    v
}

/// The next colour HL allows for a kind (0 = Default only without Colovaria).
pub fn next_colour(k: &DecorKind, c: u8) -> u8 {
    if !k.colovaria { 0 } else { ((usize::from(c) + 1) % COLOURS.len()) as u8 }
}

/// The next style variant of a kind.
pub fn next_variant(k: &DecorKind, v: u8) -> u8 {
    ((usize::from(v) + 1) % k.items.len().max(1)) as u8
}

/// Can I conjure `k` now: I know it, or I carry its recipe.
pub fn unlocked(k: &DecorKind, known: &[String], carried: impl Fn(&str) -> u32) -> bool {
    known.contains(&k.kind) || k.recipe.as_deref().is_some_and(|r| carried(r) > 0)
}

/// What a key press asks of the server (pure: the HUD state, the catalog, my Room).
#[allow(clippy::too_many_arguments)]
pub fn act(hud: &mut DecorHud, cat: &DecorCatalog, items: &[DecorItem], feet: Vec3, key: KeyCode) -> Option<RorRequest> {
    let (_, kinds) = kinds_of(cat, hud.cat);
    let ncat = cat.by_category().len().max(1);
    let nstyles = cat.styles.len();
    match (hud.page, key) {
        (_, KeyCode::Tab) => {
            hud.page = match hud.page {
                Page::Conjure => Page::Room,
                Page::Room if nstyles > 0 && super::shell::transform_enabled() => Page::Transform,
                _ => Page::Conjure,
            };
            hud.obj = 0;
            // The Transform page starts on the Room's style.
            hud.style = items.iter().find(|d| d.uid == SHELL_UID).map_or(0, |d| d.variant);
            None
        }
        (Page::Transform, KeyCode::ArrowLeft | KeyCode::ArrowRight) => {
            let n = nstyles.max(1) as u8;
            hud.style = if key == KeyCode::ArrowRight { (hud.style + 1) % n } else { (hud.style + n - 1) % n };
            None
        }
        (Page::Transform, KeyCode::KeyF) => (usize::from(hud.style) < nstyles).then_some(RorRequest::Restyle { uid: SHELL_UID, variant: hud.style, colour: u8::MAX }),
        (Page::Conjure, KeyCode::KeyQ) => {
            hud.cat = (hud.cat + ncat - 1) % ncat;
            (hud.sel, hud.variant, hud.colour) = (0, 0, 0);
            None
        }
        (Page::Conjure, KeyCode::KeyE) => {
            hud.cat = (hud.cat + 1) % ncat;
            (hud.sel, hud.variant, hud.colour) = (0, 0, 0);
            None
        }
        (Page::Conjure, KeyCode::ArrowLeft) => {
            hud.sel = (hud.sel + kinds.len().max(1) - 1) % kinds.len().max(1);
            (hud.variant, hud.colour) = (0, 0);
            None
        }
        (Page::Conjure, KeyCode::ArrowRight) => {
            hud.sel = (hud.sel + 1) % kinds.len().max(1);
            (hud.variant, hud.colour) = (0, 0);
            None
        }
        (Page::Conjure, KeyCode::KeyR) => {
            let k = kinds.get(hud.sel)?;
            hud.variant = next_variant(k, hud.variant);
            None
        }
        (Page::Conjure, KeyCode::KeyT) => {
            let k = kinds.get(hud.sel)?;
            hud.colour = next_colour(k, hud.colour);
            None
        }
        (Page::Conjure, KeyCode::KeyF | KeyCode::KeyG) => {
            let k = kinds.get(hud.sel)?;
            let place = if key == KeyCode::KeyF { Place::Near } else { Place::Here };
            Some(RorRequest::Conjure { kind: k.kind.clone(), variant: hud.variant, colour: hud.colour, place })
        }
        (Page::Room, KeyCode::ArrowLeft | KeyCode::ArrowRight) => {
            let n = items.len().max(1);
            hud.obj = if key == KeyCode::ArrowRight { (hud.obj + 1) % n } else { (hud.obj + n - 1) % n };
            None
        }
        (Page::Room, KeyCode::KeyR | KeyCode::KeyT | KeyCode::KeyG | KeyCode::KeyX) => {
            let order = nearest_first(items, feet);
            let d = order.get(hud.obj.min(order.len().saturating_sub(1)))?;
            let k = cat.kind(&d.kind)?;
            Some(match key {
                KeyCode::KeyR => RorRequest::Restyle { uid: d.uid, variant: next_variant(k, d.variant), colour: u8::MAX },
                KeyCode::KeyT => RorRequest::Restyle { uid: d.uid, variant: u8::MAX, colour: next_colour(k, d.colour) },
                KeyCode::KeyG => RorRequest::Move { uid: d.uid, place: Place::Here },
                _ => RorRequest::Vanish { uid: d.uid },
            })
        }
        _ => None,
    }
}

fn feet_of(me: &Query<(&GlobalTransform, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>) -> (Vec3, Option<shared::net::PlayerWorld>) {
    me.iter().next().map_or((Vec3::ZERO, None), |(g, w)| (g.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT, w.cloned()))
}

#[allow(clippy::too_many_arguments)]
fn keys(
    keys: Res<ButtonInput<KeyCode>>,
    view: Res<RorView>,
    cat: Res<RorCatalogView>,
    me: Query<(&GlobalTransform, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>,
    mut hud: ResMut<DecorHud>,
    mut blocked: Option<ResMut<InputBlocked>>,
    mut ui: Option<ResMut<HlUi>>,
) {
    let (feet, world) = feet_of(&me);
    let cast = super::take_conjuration_cast();
    let asked = OPEN.swap(false, std::sync::atomic::Ordering::Relaxed);
    let mine = view.sync.as_ref().is_some_and(|s| s.mine && s.inside);
    if !hud.open && hud_enabled() && ((cast && super::in_room(world.as_ref()) && mine) || (asked && super::in_room(world.as_ref()))) {
        hud.open = true;
        hud.page = Page::Conjure;
        if let Some(b) = blocked.as_deref_mut() {
            b.0 = true;
        }
        super::push(RorRequest::Sync);
        return;
    }
    if !hud.open {
        return;
    }
    if let Some(ui) = ui.as_deref_mut() {
        for n in [HUD, LEGEND_ITEM] {
            ui.request(n);
        }
    }
    // Leaving the Room closes it (no local player at all: `uipreview decor`).
    if keys.just_pressed(KeyCode::Escape) || (world.is_some() && !super::in_room(world.as_ref())) || cast {
        hud.open = false;
        if let Some(b) = blocked.as_deref_mut() {
            b.0 = false;
        }
        return;
    }
    let Some(cat) = cat.0.as_deref() else { return };
    let items: &[DecorItem] = view.sync.as_ref().map_or(&[], |s| if s.mine { &s.items[..] } else { &[] });
    for k in [KeyCode::Tab, KeyCode::KeyQ, KeyCode::KeyE, KeyCode::ArrowLeft, KeyCode::ArrowRight, KeyCode::KeyR, KeyCode::KeyT, KeyCode::KeyF, KeyCode::KeyG, KeyCode::KeyX] {
        if keys.just_pressed(k)
            && let Some(r) = act(&mut hud, cat, items, feet, k)
        {
            super::push(r);
        }
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, mut state: ResMut<DecorHud>, ui: Option<ResMut<HlUi>>, theme: Option<Res<UiTheme>>, win: Query<&Window, With<PrimaryWindow>>) {
    let (Some(mut ui), Some(theme)) = (ui, theme) else { return };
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
    if state.inst.is_some() || !theme.settled() || ui.ready(HUD).is_none() || ui.ready(LEGEND_ITEM).is_none() || !keys_ready(&mut ui, &KEYS) {
        return;
    }
    let root = commands.spawn((HudRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(480), Name::new("HL conjuration HUD"))).id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, HUD, Some(root), None, scale, phys) else { return };
    let mut player = HlAnimPlayer::default();
    // HL's `FadeUp` is the HUD leaving (opacity 1 -> 0, up 75); played backwards it is HL's arrival.
    // RC61 gate: played forwards it faded the whole HUD out, leaving only the legend spawned after it.
    player.play(&inst, "FadeUp", true);
    commands.entity(holder).insert(player);
    // HL's aiming reticle and the transfiguration slots have no part here.
    for hide in ["Reticle", "ConjurationPopUP/limitsCloud", "transfigurationBudget", "resourceTitle", "objectDescription", "descriptionDivider", "errorMessageBox"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    // HL's item bar scrolls sideways (our ScrollBox lays out a column).
    if let Some(e) = inst.get("ItemsScrollBox") {
        commands.entity(e).entry::<Node>().and_modify(|mut n| {
            n.flex_direction = FlexDirection::Row;
            n.align_items = AlignItems::End;
            n.overflow = Overflow::visible();
        });
    }
    // HL's tutorial line under the budget bar.
    if let Some(e) = inst.get("conjurationBudget/BarDescription") {
        set_shown(&mut commands, e, false);
    }
    for (name, key) in [("DPad_Left", "Q"), ("Dpad_Right", "E")] {
        if let Some(e) = inst.get(name) {
            set_text(&mut commands, e, key);
        }
    }
    // HL's item legend (its two slots), then the screen legend.
    for (slot, k, label) in [("legend_Conjure", "F", "Conjure"), ("legend_Transform", "R", "Style")] {
        // HL collapses `legend_Conjure` until an object is chosen.
        if let Some(e) = inst.get(slot) {
            set_shown(&mut commands, e, true);
        }
        let l = HlInstance { path: String::new(), names: inst.names.iter().filter_map(|(n, e)| n.strip_prefix(&format!("{slot}/")).map(|s| (s.to_owned(), *e))).collect(), classes: vec![] };
        bind_legend(&mut commands, &ui, &l, &[k], label, scale);
    }
    if let Some(panel) = inst.get("ScreenLegend/ParentLegendPanel") {
        let entries: [(&[&str], &str); 5] = [(&["T"], "Colour"), (&["G"], "Here"), (&["X"], "Vanish"), (&["Tab"], "Room"), (&["Esc"], ui.loc("Menu_Back").unwrap_or("Back"))];
        for (k, label) in entries {
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(Node { margin: UiRect::horizontal(px(12.0 * scale)), ..default() }), scale, phys) {
                bind_legend(&mut commands, &ui, &l, k, label, scale);
            }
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

/// HL's generated icon of a decor item.
pub fn icon_path(item: &str) -> String {
    format!("/Game/UI/Icons/Generated/UI_T_{item}")
}

/// HL's Colovaria icon of a colour.
pub fn colour_icon(colour: u8) -> String {
    format!("/Game/UI/Icons/Transfiguration/Colovaria/UI_T_{}", COLOURS.get(usize::from(colour)).copied().unwrap_or("Default"))
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    mut state: ResMut<DecorHud>,
    view: Res<RorView>,
    cat: Res<RorCatalogView>,
    inv: Option<Res<PlayerInventory>>,
    me: Query<(&GlobalTransform, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>,
    mut ui: Option<ResMut<HlUi>>,
    win: Query<&Window, With<PrimaryWindow>>,
    children: Query<&Children>,
    fills: Query<(), With<crate::hlui::build::HlProgressFill>>,
) {
    let (Some((_, inst)), Some(cat), Some(ui)) = (state.inst.clone(), cat.0.clone(), ui.as_deref_mut()) else { return };
    let (scale, _) = window_scale(ui, &win);
    let (feet, _) = feet_of(&me);
    let sync = view.sync.clone().unwrap_or_default();
    let carried = |id: &str| inv.as_deref().map_or(0, |i| i.items.iter().filter(|s| s.id == id).map(|s| s.qty).sum::<u32>());
    let (cat_name, kinds) = kinds_of(&cat, state.cat);
    // The bar: the category's kinds (Conjure) or my objects nearest first (Room).
    let bar: Vec<(String, bool, bool)> = match state.page {
        Page::Conjure => {
            let start = bar_start(state.sel);
            kinds.iter().enumerate().skip(start).take(bar()).map(|(i, k)| (k.item(if i == state.sel { state.variant } else { 0 }).to_owned(), i == state.sel, !unlocked(k, &sync.known, carried))).collect()
        }
        Page::Room => {
            let order = nearest_first(if sync.mine { &sync.items } else { &[] }, feet);
            let sel = state.obj.min(order.len().saturating_sub(1));
            let start = bar_start(sel);
            order.iter().enumerate().skip(start).take(bar()).map(|(i, d)| (cat.kind(&d.kind).map_or(String::new(), |k| k.item(d.variant).to_owned()), i == sel, false)).collect()
        }
        // HL's styles, as the hub floor's icons.
        Page::Transform => (0..cat.styles.len()).map(|i| (cat.structure_item(super::data::SHELL_KIND, i as u8).unwrap_or_default().to_owned(), i == usize::from(state.style), false)).collect(),
    };
    // The recipe card's note: HL's recipe icon where it has one, else its object's (RC61 gate: empty).
    let recipe_item = match state.page {
        Page::Conjure => kinds.get(state.sel).filter(|k| !sync.known.contains(&k.kind)).map(|k| icon_path(k.item(state.variant))),
        _ => None,
    };
    let paths: Vec<String> = bar.iter().map(|b| icon_path(&b.0)).chain([colour_icon(state.colour)]).chain(recipe_item.clone()).collect();
    ui.request_images(paths.iter().map(String::as_str));
    ui.request_icons([MOONSTONE_ICON]);
    let loaded = paths.iter().filter(|p| ui.image(p).is_some()).count();
    let moon = carried("Moonstone");
    let key = hash_of((state.page, state.cat, state.sel, state.variant, state.colour, state.obj, format!("{sync:?}"), moon, loaded, (scale * 100.0) as i32, (feet * 2.0).round().to_array().map(|f| f as i32)));
    if key == state.key {
        return;
    }
    state.key = key;
    // The category / page name.
    if let Some(e) = inst.get("Style") {
        let title = match state.page {
            Page::Conjure => ui.loc(&cat_name).map(str::to_owned).unwrap_or_else(|| super::label(cat_name.trim_start_matches("Sanc"))),
            Page::Room => if sync.mine { sync.host.clone() } else { format!("{}'s Room", sync.host) },
            Page::Transform => cat.styles.get(usize::from(state.style)).map_or_else(String::new, |s| super::data::style_label(s).to_owned()),
        };
        set_text(&mut commands, e, title);
    }
    for k in 0..BAR_SLOTS {
        let Some(slot) = inst.get(&format!("item1_{}", k + 1)) else { continue };
        let Some((item, sel, locked)) = bar.get(k) else {
            set_shown(&mut commands, slot, false);
            continue;
        };
        set_shown(&mut commands, slot, true);
        if let (Some(img), Some((h, _))) = (inst.get(&format!("item1_{}/TheImage", k + 1)), ui.image(&icon_path(item))) {
            set_image(&mut commands, img, h);
        }
        for (part, on) in [("selected", *sel), ("LockedOverlay", *locked), ("newIndicator", false), ("TutorialHighlight", false), ("highlightBurst", false), ("selectedRipple", false)] {
            if let Some(e) = inst.get(&format!("item1_{}/{part}", k + 1)) {
                set_shown(&mut commands, e, on);
            }
        }
    }
    // The selected thing's name, Moonstone and recipe.
    let (name, need, recipe, cost) = match state.page {
        Page::Conjure => match kinds.get(state.sel) {
            Some(k) => {
                let colour = COLOURS.get(usize::from(state.colour)).filter(|_| state.colour != 0).map(|c| format!(" · {c}")).unwrap_or_default();
                let style = if k.items.len() > 1 { format!(" · {}/{}", state.variant + 1, k.items.len()) } else { String::new() };
                let recipe = (!sync.known.contains(&k.kind)).then(|| k.recipe.clone()).flatten();
                (format!("{}{style}{colour}", super::label(&k.kind)), Some(k.moonstone()), recipe, k.budget)
            }
            None => (String::new(), None, None, 0),
        },
        Page::Room => {
            let order = nearest_first(if sync.mine { &sync.items } else { &[] }, feet);
            match order.get(state.obj.min(order.len().saturating_sub(1))) {
                Some(d) => {
                    // A server value: checked access (an unknown colour shows none instead of a panic).
                    let colour = COLOURS.get(usize::from(d.colour)).filter(|_| d.colour != 0).map(|c| format!(" · {c}")).unwrap_or_default();
                    (format!("{}{colour}", super::label(&d.kind)), None, None, 0)
                }
                None => (String::new(), None, None, 0),
            }
        }
        Page::Transform => (String::new(), None, None, 0),
    };
    if let Some(e) = inst.get("objectName") {
        set_text(&mut commands, e, name);
    }
    let notes: Vec<(String, u32, u32, Option<String>)> = need.into_iter().map(|n| ("Moonstone".to_owned(), moon, n, Some(MOONSTONE_ICON.to_owned()))).chain(recipe.map(|r| (super::label(&r), carried(&r), 1, Some(r)))).collect();
    ui.request_icons(notes.iter().filter_map(|n| n.3.as_deref()));
    for k in 0..5 {
        let Some(slot) = inst.get(&format!("resource{}", k + 1)) else { continue };
        let Some((label, have, want, icon)) = notes.get(k) else {
            set_shown(&mut commands, slot, false);
            continue;
        };
        set_shown(&mut commands, slot, true);
        for (part, text) in [("ItemName", label.clone()), ("CurrentCountText", have.to_string()), ("RequiredCountText", want.to_string())] {
            if let Some(e) = inst.get(&format!("resource{}/{part}", k + 1)) {
                set_text(&mut commands, e, text);
            }
        }
        let h = icon.as_deref().and_then(|i| ui.icon(i)).or_else(|| (*want == 1 && icon.as_deref() != Some(MOONSTONE_ICON)).then(|| recipe_item.as_deref().and_then(|p| ui.image(p).map(|(h, _)| h))).flatten());
        if let (Some(e), Some(h)) = (inst.get(&format!("resource{}/ingredientIcon", k + 1)), h) {
            set_image(&mut commands, e, h);
        }
    }
    if let Some(p) = inst.get("ResourcePanel") {
        set_shown(&mut commands, p, !notes.is_empty());
    }
    // HL's budget bar: what the Room holds (HL's budget cost) and what the chosen object would add.
    let cap = sync.budget.1.max(1) as f32;
    for (bar, frac) in [("conjurationBudget/ProgressBar_CurrentlyUsed", sync.budget.0 as f32 / cap), ("conjurationBudget/ProgressBar_ObjectCost", (sync.budget.0 + cost) as f32 / cap)] {
        let Some(e) = inst.get(bar) else { continue };
        let pct = frac.clamp(0.0, 1.0) * 100.0;
        for c in children.iter_descendants(e).filter(|c| fills.contains(*c)) {
            commands.entity(c).entry::<Node>().and_modify(move |mut n| n.width = percent(pct));
        }
    }
    // HL's item legend: `F Conjure` on the conjure page, `F Transform` on the transform page.
    if let Some(e) = inst.get("legend_Conjure") {
        set_shown(&mut commands, e, state.page != Page::Room);
    }
    if let Some(e) = inst.get("legend_Conjure/textString") {
        set_text(&mut commands, e, if state.page == Page::Transform { "Transform" } else { "Conjure" });
    }
    if let Some(e) = inst.get("legend_Transform") {
        set_shown(&mut commands, e, state.page != Page::Transform);
    }
}

/// `uipreview decor`: my Room with a chair and a mirror, the chair learned.
pub fn sample_view() -> RorView {
    let item = |uid, kind: &str, variant, colour, x| DecorItem { uid, kind: kind.into(), variant, colour, pos: Vec3::new(x, 0.0, 1.0), yaw: 0.0, spot: None };
    let sync = shared::ror::RorSync {
        ok: true,
        host: "Ada Pemberton".into(),
        mine: true,
        inside: true,
        items: vec![item(1, "Sanc_Chair", 1, 2, 1.0), item(2, "Sanc_Globe", 0, 0, 3.0)],
        known: vec!["Sanc_Chair".into()],
        budget: (454, 250_000),
        count: (2, 120),
        ..default()
    };
    RorView { sync: Some(sync), ..default() }
}

/// HL's Moonstone icon (an item id for `HlUi::request_icons`).
pub const MOONSTONE_ICON: &str = "Moonstone";

/// A refusal shows in HL's error box.
fn error_box(mut commands: Commands, mut state: ResMut<DecorHud>, view: Res<RorView>, mut players: Query<&mut HlAnimPlayer>) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let Some(s) = view.sync.as_ref() else { return };
    if view.at <= state.error_at {
        return;
    }
    state.error_at = view.at;
    let refused = !s.ok && !s.text.is_empty();
    if let Some(e) = inst.get("errorMessageBox") {
        set_shown(&mut commands, e, refused);
    }
    if !refused {
        return;
    }
    if let Some(e) = inst.get("errorMessage") {
        set_text(&mut commands, e, s.text.clone());
    }
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(&inst, "ShowErrorMessage", false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> DecorCatalog {
        DecorCatalog::from_rows(&super::super::data::tests::rows())
    }

    #[test]
    fn pages_and_keys() {
        let c = cat();
        let mut h = DecorHud::default();
        assert_eq!(kinds_of(&c, 0).0, "SancFurnitureChairs");
        assert!(act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyR).is_none());
        assert_eq!(h.variant, 1, "the chair's second style");
        assert!(act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyT).is_none());
        assert_eq!(h.colour, 1);
        assert_eq!(act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyF), Some(RorRequest::Conjure { kind: "Sanc_Chair".into(), variant: 1, colour: 1, place: Place::Near }));
        assert!(matches!(act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyG), Some(RorRequest::Conjure { place: Place::Here, .. })));
        // The next category: the wall mirror, which HL's class lets change colour too.
        act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyE);
        assert_eq!((h.cat, h.sel, h.variant, h.colour), (1, 0, 0, 0));
        assert_eq!(kinds_of(&c, h.cat).1[0].kind, "Sanc_Mirrors_Wall");
        act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyE);
        assert_eq!(h.cat, 0, "categories wrap");
        // The Room page acts on the nearest object.
        let near = DecorItem { uid: 2, kind: "Sanc_Chair".into(), variant: 0, colour: 0, pos: Vec3::new(1.0, 0.0, 0.0), yaw: 0.0, spot: None };
        let far = DecorItem { uid: 1, pos: Vec3::new(9.0, 0.0, 0.0), ..near.clone() };
        let items = [far.clone(), near.clone()];
        act(&mut h, &c, &items, Vec3::ZERO, KeyCode::Tab);
        assert_eq!(h.page, Page::Room);
        assert_eq!(act(&mut h, &c, &items, Vec3::ZERO, KeyCode::KeyX), Some(RorRequest::Vanish { uid: 2 }));
        assert_eq!(act(&mut h, &c, &items, Vec3::ZERO, KeyCode::KeyR), Some(RorRequest::Restyle { uid: 2, variant: 1, colour: u8::MAX }));
        assert_eq!(act(&mut h, &c, &items, Vec3::ZERO, KeyCode::KeyT), Some(RorRequest::Restyle { uid: 2, variant: u8::MAX, colour: 1 }));
        act(&mut h, &c, &items, Vec3::ZERO, KeyCode::ArrowRight);
        assert_eq!(act(&mut h, &c, &items, Vec3::ZERO, KeyCode::KeyG), Some(RorRequest::Move { uid: 1, place: Place::Here }));
        assert!(act(&mut h, &c, &[], Vec3::ZERO, KeyCode::KeyX).is_none(), "nothing to vanish");
        // Transform (ror-shell): HL's styles, starting on the Room's own; F transforms the whole Room.
        let shell = DecorItem { uid: SHELL_UID, kind: "Sanc_FloorHub".into(), variant: 2, ..near.clone() };
        let items = [near.clone(), shell];
        act(&mut h, &c, &items, Vec3::ZERO, KeyCode::Tab);
        if super::super::shell::transform_enabled() {
            assert_eq!((h.page, h.style), (Page::Transform, 2));
            act(&mut h, &c, &items, Vec3::ZERO, KeyCode::ArrowRight);
            assert_eq!(act(&mut h, &c, &items, Vec3::ZERO, KeyCode::KeyF), Some(RorRequest::Restyle { uid: SHELL_UID, variant: 3, colour: u8::MAX }));
            act(&mut h, &c, &items, Vec3::ZERO, KeyCode::ArrowRight);
            assert_eq!(h.style, 0, "styles wrap");
            act(&mut h, &c, &items, Vec3::ZERO, KeyCode::Tab);
        }
        assert_eq!(h.page, Page::Conjure);
        assert_eq!(nearest_first(&items, Vec3::ZERO).len(), 1, "the Room's style isn't an object");
    }

    #[test]
    fn bars_locks_and_icons() {
        let c = cat();
        let chair = c.kind("Sanc_Chair").unwrap();
        assert!(!unlocked(chair, &[], |_| 0));
        assert!(unlocked(chair, &[], |r| u32::from(r == "Recipe_Transfiguration_Sanc_Chair")));
        assert!(unlocked(chair, &["Sanc_Chair".to_owned()], |_| 0));
        if bar() == 7 {
            assert_eq!((bar_start(3), bar_start(7), bar_start(17)), (0, 7, 14));
        }
        assert_eq!(icon_path("Sanc_Chair_01_Potnr"), "/Game/UI/Icons/Generated/UI_T_Sanc_Chair_01_Potnr");
        assert_eq!(colour_icon(2), "/Game/UI/Icons/Transfiguration/Colovaria/UI_T_Blue");
        let mut nc = chair.clone();
        nc.colovaria = false;
        assert_eq!(next_colour(&nc, 0), 0);
        assert_eq!(next_colour(chair, 8), 0, "colours wrap to HL's Default");
        assert_eq!(next_variant(chair, 1), 0);
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((keys, build, refresh, error_box));
        s.initialize(&mut world).unwrap();
    }
}
