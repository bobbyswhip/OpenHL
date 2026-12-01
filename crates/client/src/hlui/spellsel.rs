//! U01: HL's spell-assignment screen (`UI_BP_ActionSelection_MKB`, HL's "Spell Selection"
//! menu) bound to our server-persisted loadout (`net::combat::ClientLoadout`, four sets of four
//! slots; docs/design/combat-feel.md). `K` opens it, `Esc` drops a held spell / closes.
//!
//! - Left: HL's four spell sets (`commonActionsPC/loadout1..4`, each a `UI_BP_SpellSelectionGroup`
//!   of four `UI_BP_SelectionRingItem`s); the active set plays HL's `toActive`. The mouse wheel
//!   or `Tab` / `Shift+Tab` switch the active set (HL MKB: `Generic_Scroll`).
//! - Under it: HL's Essential grid (`UI_BP_UnslottableSpells`): Basic Cast, Revelio, Protego and
//!   Alohomora (the ones our game has that never take a slot).
//! - Middle: every slottable spell (`SpellScrollBox`, HL's ring items in a grid). Learned ones can
//!   be picked up; the rest are dimmed and locked ("learn it in class", from `SchoolSync`).
//! - Right: HL's details panel (`UI_BP_FG_ActionSelectionDetails`): HL's name, type label
//!   (`SpellType_*`) and description strings.
//!
//! Assigning: click a spell (it is held), then click any slot, or press `1`-`4` for the active
//! set's slot. Clicking a filled slot picks it up; clicking another slot then swaps (same set) or
//! copies it (another set). Right-click clears a slot. A spell appears at most once per set (HL's
//! rule; placing it moves the old copy's slot to the displaced spell). Every edit is one
//! `LoadoutIntent` (`SetLoadout`): the server sanitises, persists and answers `LoadoutSync`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use bevy::input::mouse::AccumulatedMouseScroll;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::combat::{DEFAULT_ORDER, LOADOUT_SETS, LOADOUT_SLOTS, LoadoutSets, SetLoadout, Spell, SpellCategory, category};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, bind_legend, desired_size, keys_ready, plain_text, set_image, set_opacity, set_shown, set_text, spawn_widget};
use crate::camera::InputBlocked;
use crate::net::combat::{ClientLoadout, LoadoutIntent};
use crate::ui_theme::UiTheme;

pub const SCREEN: &str = "UI_BP_ActionSelection_MKB";
pub const RING_ITEM: &str = "UI_BP_SelectionRingItem";
const LEGEND_ITEM: &str = "UI_BP_LegendItem";
const STRIDE: usize = 4;
/// The details panel's text width (design px, inside HL's 600 px panel).
const DETAILS_TEXT_W: f32 = 520.0;
/// The spell list's tile scale.
const LIST_SCALE: f32 = 0.7;
/// The open key and the slot keys (remappable, `crate::bindings`).
fn open_key() -> KeyCode {
    crate::bindings::key(crate::bindings::Act::SpellSelect)
}
fn slot_keys() -> [KeyCode; LOADOUT_SLOTS] {
    use crate::bindings::{Act, key};
    [key(Act::Spell1), key(Act::Spell2), key(Act::Spell3), key(Act::Spell4)]
}

/// HL's string key for a spell (name = the key, description = `<key>_desc`).
pub fn loc_key(s: Spell) -> &'static str {
    match s {
        Spell::BasicCast => "Stupefy",
        Spell::Stupefy => "StupefySpecial_Send",
        Spell::Diffindo => "diffindo",
        Spell::Bombarda => "Expulso",
        s => shared::school::spell_key(s),
    }
}

/// HL's type label key (`SpellType_*`; the uncoloured ones are HL's "Essential").
fn type_key(s: Spell) -> (&'static str, &'static str) {
    match category(s) {
        SpellCategory::Control => ("SpellType_CrowdControl", "Control"),
        SpellCategory::Force => ("SpellType_Forceful", "Force"),
        SpellCategory::Damage => ("SpellType_HeavyDamage", "Damage"),
        _ => ("Menu_PassiveSpells", "Essential"),
    }
}

/// HL's Essential grid entries we keep: (widget, HL string key, icon id).
const ESSENTIALS: [(&str, &str, &str); 4] = [("basicCast", "Stupefy", "spell_basicCast"), ("revelio", "Revelio", "revelio"), ("protego", "Protego", "protego"), ("alohomora", "Alohomora", "alohomora")];
/// HL's Essential entries with nothing behind them here (slottable here, or cut from release).
const ESSENTIAL_HIDDEN: [&str; 4] = ["stupefy", "oppugno", "ancientMagic", "petrificus"];

/// What the cursor holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Held {
    List(Spell),
    Slot(usize, usize),
}

#[derive(Resource, Default)]
pub struct HlSpellSel {
    pub open: bool,
    pub held: Option<Held>,
    /// The spell (or Essential entry) the details panel shows.
    pub focus: Option<Focus>,
    root: Option<Entity>,
    inst: Option<(Entity, HlInstance)>,
    list: Vec<(Spell, Entity, HlInstance)>,
    built_scale: f32,
    key: u64,
    /// The set `toActive` last played for.
    shown_active: Option<u8>,
    /// Last drawn slots (to play HL's `SlotUpdatedAnimation` on the ones that changed).
    shown_sets: Option<LoadoutSets>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Focus {
    Spell(Spell),
    Essential(usize),
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum SAct {
    Slot(usize, usize),
    List(Spell),
    Essential(usize),
}

pub fn register(app: &mut App) {
    app.init_resource::<HlSpellSel>()
        .add_message::<LoadoutIntent>()
        .add_systems(Update, (toggle, build, refresh, clicks, keys).chain().in_set(crate::net::NetSet))
        .add_systems(Update, debug_script.in_set(crate::net::NetSet));
}

/// The spell grid: HL's slottable spells (`DEFAULT_ORDER`), plus the Unforgivables on a server that
/// unlocked them.
fn grid_spells() -> Vec<Spell> {
    DEFAULT_ORDER.iter().copied().chain([Spell::Crucio, Spell::Imperio, Spell::AvadaKedavra].into_iter().filter(|s| shared::combat::player_castable(*s))).collect()
}

/// Learned (assignable) and seen-but-not-learned spells. Ungated players (and uipreview, with no
/// school state) have every spell.
pub fn learned(school: Option<&crate::school::SchoolView>) -> (Vec<Spell>, Vec<Spell>) {
    // Spell gameplay: on a server that unlocked the Unforgivables (`combat.unforgivables_unlocked`,
    // replicated; off on this project's servers) they are assignable without learning.
    let unforgivables: Vec<Spell> = [Spell::Crucio, Spell::Imperio, Spell::AvadaKedavra].into_iter().filter(|s| shared::combat::player_castable(*s)).collect();
    let Some(sync) = school.and_then(|s| s.sync.as_ref()).filter(|s| s.gated) else { return (DEFAULT_ORDER.iter().copied().chain(unforgivables).collect(), vec![]) };
    let has = |list: &[String], s: Spell| list.iter().any(|k| k == shared::school::spell_key(s));
    let l = DEFAULT_ORDER.iter().copied().filter(|s| has(&sync.spells, *s)).chain(unforgivables).collect();
    let i = DEFAULT_ORDER.iter().copied().filter(|s| !has(&sync.spells, *s) && has(&sync.introduced, *s)).collect();
    (l, i)
}

/// Puts `v` in `sets[s][k]`; a copy of `v` elsewhere in that set takes the displaced spell (HL:
/// one copy per set).
pub fn place(sets: &mut LoadoutSets, s: usize, k: usize, v: u8) {
    let old = sets[s][k];
    if v != 0
        && let Some(j) = (0..LOADOUT_SLOTS).find(|&j| j != k && sets[s][j] == v)
    {
        sets[s][j] = old;
    }
    sets[s][k] = v;
}

/// A click on slot (s, k) with `held`: the new sets (None = no edit) and what stays held.
pub fn slot_click(sets: &LoadoutSets, held: Option<Held>, s: usize, k: usize) -> (Option<LoadoutSets>, Option<Held>) {
    let mut out = *sets;
    match held {
        Some(Held::List(sp)) => {
            place(&mut out, s, k, sp as u8);
            (Some(out), None)
        }
        Some(Held::Slot(s2, k2)) if (s2, k2) == (s, k) => (None, None),
        Some(Held::Slot(s2, k2)) if s2 == s => {
            out[s].swap(k, k2);
            (Some(out), None)
        }
        Some(Held::Slot(s2, k2)) => {
            let v = sets[s2][k2];
            place(&mut out, s, k, v);
            (Some(out), None)
        }
        None if sets[s][k] != 0 => (None, Some(Held::Slot(s, k))),
        None => (None, None),
    }
}

fn held_spell(sets: &LoadoutSets, h: Held) -> Option<Spell> {
    match h {
        Held::List(s) => Some(s),
        Held::Slot(s, k) => Spell::from_u8(sets[s][k]),
    }
}

fn toggle(keys: Res<ButtonInput<KeyCode>>, mut state: ResMut<HlSpellSel>, mut blocked: ResMut<InputBlocked>, mut ui: ResMut<HlUi>) {
    if state.open {
        for n in [SCREEN, RING_ITEM, LEGEND_ITEM] {
            ui.request(n);
        }
    }
        if !state.open && keys.just_pressed(open_key()) && !blocked.0 {
        state.open = true;
        state.held = None;
        state.focus = None;
        blocked.0 = true;
    } else if state.open && (keys.just_pressed(KeyCode::Escape) || (keys.just_pressed(open_key()))) {
        if state.held.is_some() && keys.just_pressed(KeyCode::Escape) {
            state.held = None;
        } else {
            state.open = false;
            blocked.0 = false;
        }
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(mut commands: Commands, mut state: ResMut<HlSpellSel>, mut ui: ResMut<HlUi>, theme: Res<UiTheme>, win: Query<&Window, With<PrimaryWindow>>) {
    let (scale, phys) = window_scale(&ui, &win);
    if !state.open || (state.inst.is_some() && (scale - state.built_scale).abs() > 0.01) {
        if let Some(r) = state.root.take()
            && let Ok(mut e) = commands.get_entity(r)
        {
            e.despawn();
        }
        state.inst = None;
        state.list.clear();
        state.shown_active = None;
        state.shown_sets = None;
        if !state.open {
            return;
        }
    }
    if state.inst.is_some() || !theme.settled() || [SCREEN, RING_ITEM, LEGEND_ITEM].iter().any(|n| ui.ready(n).is_none()) || !keys_ready(&mut ui, &["Mouse_LeftClick", "Mouse_RightClick", "Mouse_Wheel", "Esc"]) {
        return;
    }
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.55)),
            GlobalZIndex(520),
            Name::new("HL spell selection"),
        ))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, SCREEN, Some(root), None, scale, phys) else { return };
    // Rich-text key callouts under each set (HL's controller glyphs) and the video popup: none here.
    for s in 1..=LOADOUT_SETS {
        for n in ["mainCallouts"] {
            if let Some(e) = inst.get(&format!("commonActionsPC/loadout{s}/{n}")) {
                set_shown(&mut commands, e, false);
            }
        }
        for k in 1..=LOADOUT_SLOTS {
            if let Some(e) = inst.get(&format!("commonActionsPC/loadout{s}/locked{k}")) {
                set_shown(&mut commands, e, false);
            }
            if let Some(b) = inst.get(&format!("commonActionsPC/loadout{s}/item{k}/TheButton")) {
                commands.entity(b).insert(SAct::Slot(s - 1, k - 1));
            }
        }
    }
    for n in ["commonActionsPC/groupNotification", "VideoPopup", "details/videoPanel", "sceneBlur"] {
        if let Some(e) = inst.get(n) {
            set_shown(&mut commands, e, false);
        }
    }
    for n in ESSENTIAL_HIDDEN {
        if let Some(e) = inst.get(&format!("essentialSpells/{n}")) {
            set_shown(&mut commands, e, false);
        }
    }
    for (i, (w, ..)) in ESSENTIALS.iter().enumerate() {
        for n in ["lockOverlay", "spellLock"] {
            if let Some(e) = inst.get(&format!("essentialSpells/{w}/{n}")) {
                set_shown(&mut commands, e, false);
            }
        }
        if let Some(b) = inst.get(&format!("essentialSpells/{w}/itemButton")) {
            commands.entity(b).insert(SAct::Essential(i));
        }
    }
    // The spell list: HL fills `SpellScrollBox` from code; HL's ring items in a grid.
    // The list's ring items at 70 %: HL's item art overflows its widget, and full-size tiles made
    // the screen wider than 1920 (ui-9: sets and details cut at the edges, tiles overlapping).
    let cell = desired_size(&ui, RING_ITEM).max(Vec2::splat(96.0)) * LIST_SCALE;
    let gap = 36.0;
    if let Some(sb) = inst.get("SpellScrollBox/UI_BP_SimpleScrollBox") {
        let (w, h) = ((cell.x * STRIDE as f32 + gap * (STRIDE as f32 - 1.0) + 20.0) * scale, 650.0 * scale);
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
    let mut list = vec![];
    if let Some(content) = inst.get("SpellScrollBox/UI_BP_SimpleScrollBox/ScrollContent") {
        let grid = commands
            .spawn((
                Node {
                    display: Display::Grid,
                    grid_template_columns: vec![RepeatedGridTrack::px(STRIDE as u16, cell.x * scale)],
                    grid_auto_rows: vec![GridTrack::px(cell.y * scale)],
                    column_gap: px(gap * scale),
                    row_gap: px(gap * scale),
                    padding: UiRect::all(px(10.0 * scale)),
                    ..default()
                },
                ChildOf(content),
            ))
            .id();
        for (n, sp) in grid_spells().iter().enumerate() {
            let node = Node { grid_row: GridPlacement::start((n / STRIDE + 1) as i16), grid_column: GridPlacement::start((n % STRIDE + 1) as i16), width: px(cell.x * scale), height: px(cell.y * scale), ..default() };
            let Some((h, b)) = spawn_widget(&mut commands, &ui, &theme, RING_ITEM, Some(grid), Some(node), scale * LIST_SCALE, phys) else { continue };
            if let Some(btn) = b.get("TheButton") {
                commands.entity(btn).insert(SAct::List(*sp));
            }
            list.push((*sp, h, b));
        }
    }
    // Legend: select / assign, clear, switch set, back.
    if let Some(panel) = inst.get("legend/ParentLegendPanel") {
        let size = desired_size(&ui, LEGEND_ITEM);
        let rows: [(&[&str], String); 4] = [
            (&["Mouse_LeftClick"], ui.loc("Legend_AssignSpellNB").unwrap_or("Assign Spell").to_owned()),
            (&["Mouse_RightClick"], "Clear".to_owned()),
            (&["Mouse_Wheel"], "Spell Set".to_owned()),
            (&["Esc"], ui.loc("Legend_BackNoButton").unwrap_or("Back").to_owned()),
        ];
        for (keys, label) in rows {
            let node = Node { margin: UiRect::horizontal(px(12.0 * scale)), min_height: px(size.y.max(40.0) * scale), ..default() };
            if let Some((_, l)) = spawn_widget(&mut commands, &ui, &theme, LEGEND_ITEM, Some(panel), Some(node), scale, phys) {
                bind_legend(&mut commands, &ui, &l, keys, &label, scale);
            }
        }
    }
    if let Some(e) = inst.get("legend/CategoryLabel") {
        set_shown(&mut commands, e, false);
    }
    if let Some(e) = inst.get("details/CanvasPanel_0") {
        set_shown(&mut commands, e, false);
    }
    // HL wraps the details text from code. Unwrapped, a long description widened the row, and the
    // screen's ScaleBox then shrank everything into a corner (ui-9 `_locked`).
    for n in ["details/spellDescription", "details/SpellRequirementText", "details/spellTitle"] {
        if let Some(e) = inst.get(n) {
            let w = px(DETAILS_TEXT_W * scale);
            commands.entity(e).entry::<Node>().and_modify(move |mut n| {
                n.max_width = w;
                n.flex_shrink = 1.0;
            });
            commands.entity(e).try_insert(bevy::text::TextLayout { linebreak: bevy::text::LineBreak::WordBoundary, ..Default::default() });
        }
    }
    // ui-14: still 4 lines for Confringo in a panel that fits 3 at HL's size. HL's panel is
    // authored for short descriptions; a smaller description font (once per build) fits it.
    if let Some(e) = inst.get("details/spellDescription") {
        commands.entity(e).entry::<TextFont>().and_modify(|mut f| {
            if let bevy::text::FontSize::Px(v) = f.font_size {
                f.font_size = bevy::text::FontSize::Px(v * 0.8);
            }
        });
    }
    // ui-11/13: Confringo's long text ran past the panel's bottom border. bevy_ui clips a node's
    // children, not its own text, so the clip goes on the column that holds the text (it fills
    // the panel's overlay, whose size the panel art sets).
    for n in ["details/missionContent", "details/Overlay_0"] {
        if let Some(e) = inst.get(n) {
            commands.entity(e).entry::<Node>().and_modify(|mut n| n.overflow = Overflow::clip());
        }
    }
    state.root = Some(root);
    state.inst = Some((holder, inst));
    state.list = list;
    state.built_scale = scale;
    state.key = 0;
}

fn hash_of(h: impl Hash) -> u64 {
    let mut s = DefaultHasher::new();
    h.hash(&mut s);
    s.finish()
}

fn spell_icon_handle(ui: &HlUi, s: Spell) -> Option<Handle<Image>> {
    ui.icon(super::hud::spell_icon(s))
}

/// One ring item: icon (dimmed when locked), held burst.
fn bind_ring(commands: &mut Commands, ui: &HlUi, inst: &HlInstance, prefix: &str, spell: Option<Spell>, locked: bool, held: bool) {
    let g = |n: &str| inst.get(&format!("{prefix}{n}"));
    if let Some(e) = g("TheImage") {
        match spell.and_then(|s| spell_icon_handle(ui, s)) {
            Some(img) => {
                set_image(commands, e, img);
                set_shown(commands, e, true);
                set_opacity(commands, e, if locked { 0.3 } else { 1.0 });
            }
            None => set_shown(commands, e, false),
        }
    }
    if let Some(e) = g("selectedBurst") {
        set_shown(commands, e, held);
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh(
    mut commands: Commands,
    mut state: ResMut<HlSpellSel>,
    mut ui: ResMut<HlUi>,
    loadout: Option<Res<ClientLoadout>>,
    school: Option<Res<crate::school::SchoolView>>,
    mut players: Query<(&HlInstance, &mut HlAnimPlayer)>,
) {
    let Some((holder, inst)) = state.inst.clone() else { return };
    let lo = loadout.map(|l| l.clone()).unwrap_or_default();
    let (learned, introduced) = learned(school.as_deref());
    let grid = grid_spells();
    ui.request_icons(grid.iter().map(|s| super::hud::spell_icon(*s)).chain(ESSENTIALS.iter().map(|e| e.2)));
    let icons = grid.iter().filter(|s| spell_icon_handle(&ui, **s).is_some()).count();
    let key = hash_of((lo.sets, lo.active, state.held, state.focus, &learned, &introduced, icons, ui.loc.is_some()));
    if key == state.key {
        return;
    }
    state.key = key;
    let held = state.held;
    // Sets.
    for s in 0..LOADOUT_SETS {
        for k in 0..LOADOUT_SLOTS {
            let prefix = format!("commonActionsPC/loadout{}/item{}/", s + 1, k + 1);
            bind_ring(&mut commands, &ui, &inst, &prefix, Spell::from_u8(lo.sets[s][k]), false, held == Some(Held::Slot(s, k)));
        }
    }
    if let Ok((i, mut p)) = players.get_mut(holder) {
        if state.shown_active != Some(lo.active) {
            if let Some(old) = state.shown_active {
                p.play(i, &format!("commonActionsPC/loadout{}/toActive", old + 1), true);
            }
            p.play(i, &format!("commonActionsPC/loadout{}/toActive", lo.active + 1), false);
            state.shown_active = Some(lo.active);
        }
        if let Some(old) = state.shown_sets {
            for s in 0..LOADOUT_SETS {
                for k in 0..LOADOUT_SLOTS {
                    if old[s][k] != lo.sets[s][k] && lo.sets[s][k] != 0 {
                        p.play(i, &format!("commonActionsPC/loadout{}/item{}/SlotUpdatedAnimation", s + 1, k + 1), false);
                    }
                }
            }
        }
        state.shown_sets = Some(lo.sets);
    }
    // Inactive sets dimmed a little (HL's `toActive` brightens the active one).
    for s in 0..LOADOUT_SETS {
        if let Some(e) = inst.get(&format!("commonActionsPC/loadout{}", s + 1)) {
            set_opacity(&mut commands, e, if s as u8 == lo.active { 1.0 } else { 0.7 });
        }
    }
    // List.
    for (sp, _, b) in &state.list {
        let locked = !learned.contains(sp);
        bind_ring(&mut commands, &ui, b, "", Some(*sp), locked, held == Some(Held::List(*sp)));
    }
    // Essentials keep HL's authored icons; ours if HL's brush is missing.
    for (w, _, icon) in ESSENTIALS {
        if let (Some(e), Some(img)) = (inst.get(&format!("essentialSpells/{w}/TheImage")), ui.icon(icon)) {
            set_image(&mut commands, e, img);
        }
    }
    // Details.
    let focus = state.focus.or_else(|| held.and_then(|h| held_spell(&lo.sets, h)).map(Focus::Spell));
    let d = |n: &str| inst.get(&format!("details/{n}"));
    if let Some(e) = d("CanvasPanel_0") {
        set_shown(&mut commands, e, focus.is_some());
        set_opacity(&mut commands, e, 1.0);
    }
    let Some(focus) = focus else { return };
    let (name_key, fallback, type_label, locked) = match focus {
        Focus::Spell(s) => {
            let (tk, tf) = type_key(s);
            (loc_key(s), shared::school::spell_key(s), ui.loc(tk).unwrap_or(tf).trim().to_owned(), !learned.contains(&s))
        }
        Focus::Essential(i) => (ESSENTIALS[i].1, ESSENTIALS[i].1, ui.loc("Menu_PassiveSpells").unwrap_or("Essential").to_owned(), false),
    };
    if let Some(e) = d("spellTitle") {
        set_text(&mut commands, e, ui.loc(name_key).unwrap_or(fallback));
    }
    if let Some(e) = d("spellTypeLabel") {
        set_text(&mut commands, e, type_label);
    }
    if let Some(e) = d("spellDescription") {
        let desc = ui.loc(&format!("{name_key}_desc")).map(plain_text).unwrap_or_default();
        set_text(&mut commands, e, desc);
    }
    if let Some(e) = d("lockedPanel") {
        set_shown(&mut commands, e, locked);
    }
    if locked && let Some(e) = d("SpellRequirementText") {
        let seen = matches!(focus, Focus::Spell(s) if introduced.contains(&s));
        let t = if seen { "Practise it in class to learn it" } else { "Learn it in class" };
        set_text(&mut commands, e, format!("{}: {t}", ui.loc("Menu_Locked").unwrap_or("Locked")));
    }
}

fn send(out: &mut MessageWriter<LoadoutIntent>, sets: LoadoutSets, active: u8) {
    out.write(LoadoutIntent(SetLoadout { sets, active }));
}

#[allow(clippy::too_many_arguments)]
fn clicks(
    q: Query<(&Interaction, &SAct), Changed<Interaction>>,
    mut state: ResMut<HlSpellSel>,
    loadout: Option<Res<ClientLoadout>>,
    school: Option<Res<crate::school::SchoolView>>,
    mouse: Res<ButtonInput<MouseButton>>,
    mut hovered: Local<Option<SAct>>,
    mut out: MessageWriter<LoadoutIntent>,
) {
    if !state.open {
        *hovered = None;
        return;
    }
    let lo = loadout.map(|l| l.clone()).unwrap_or_default();
    let (learned, _) = learned(school.as_deref());
    for (i, act) in &q {
        match i {
            Interaction::Hovered => *hovered = Some(*act),
            Interaction::None if *hovered == Some(*act) => *hovered = None,
            _ => {}
        }
        if *i != Interaction::Pressed {
            continue;
        }
        match *act {
            SAct::List(sp) => {
                state.focus = Some(Focus::Spell(sp));
                state.held = if learned.contains(&sp) && state.held != Some(Held::List(sp)) { Some(Held::List(sp)) } else { None };
            }
            SAct::Essential(i) => {
                state.focus = Some(Focus::Essential(i));
                state.held = None;
            }
            SAct::Slot(s, k) => {
                let (edit, held) = slot_click(&lo.sets, state.held, s, k);
                state.held = held;
                state.focus = held.and_then(|h| held_spell(&lo.sets, h)).map(Focus::Spell).or(state.focus);
                if let Some(sets) = edit {
                    send(&mut out, sets, lo.active);
                }
            }
        }
    }
    if mouse.just_pressed(MouseButton::Right)
        && let Some(SAct::Slot(s, k)) = *hovered
        && lo.sets[s][k] != 0
    {
        let mut sets = lo.sets;
        sets[s][k] = 0;
        state.held = None;
        send(&mut out, sets, lo.active);
    }
}

/// `1`-`4` assign the held spell to the active set's slot; wheel / Tab switch the active set.
fn keys(keys: Res<ButtonInput<KeyCode>>, scroll: Res<AccumulatedMouseScroll>, mut state: ResMut<HlSpellSel>, loadout: Option<Res<ClientLoadout>>, mut out: MessageWriter<LoadoutIntent>) {
    if !state.open {
        return;
    }
    let lo = loadout.map(|l| l.clone()).unwrap_or_default();
    let active = lo.active as usize;
    if let Some(h) = state.held
        && let Some(k) = slot_keys().iter().position(|c| keys.just_pressed(*c))
        && let Some(sp) = held_spell(&lo.sets, h)
    {
        let mut sets = lo.sets;
        place(&mut sets, active, k, sp as u8);
        state.held = None;
        send(&mut out, sets, lo.active);
        return;
    }
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let step = if keys.just_pressed(KeyCode::Tab) {
        if shift { -1 } else { 1 }
    } else if scroll.delta.y.abs() > 0.0 {
        if scroll.delta.y > 0.0 { -1 } else { 1 }
    } else {
        0
    };
    if step != 0 {
        let next = (active as i32 + step).rem_euclid(LOADOUT_SETS as i32) as u8;
        send(&mut out, lo.sets, next);
    }
}

/// `OPENHL_UI_SPELLSEL_SCRIPT="20:open,24:hold:Glacius,26:slot:1:2,30:hold:Accio,32:key:3,36:set:2,40:clear:0:0,44:close"`
/// (tester bot runs, no key input): seconds after the local player exists. `hold:<Spell>` picks a
/// list spell, `slot:<set>:<slot>` clicks a slot (0-based), `key:<1-4>` assigns the held spell to
/// the active set, `set:<n>` makes set n (0-based) active, `clear:<set>:<slot>` right-clicks.
fn debug_script(world: &mut World, mut st: Local<Option<(Vec<(f32, String)>, Option<f32>)>>) {
    let st = st.get_or_insert_with(|| {
        let steps = std::env::var("OPENHL_UI_SPELLSEL_SCRIPT").unwrap_or_default();
        let steps = steps.split(',').filter_map(|s| s.split_once(':')).filter_map(|(t, p)| Some((t.trim().parse::<f32>().ok()?, p.trim().to_owned()))).collect();
        (steps, None)
    });
    if st.0.is_empty() {
        return;
    }
    let now = world.resource::<Time<Real>>().elapsed_secs();
    if st.1.is_none() {
        let mut q = world.query_filtered::<(), With<crate::camera::LocalPlayer>>();
        if q.iter(world).next().is_none() {
            return;
        }
        st.1 = Some(now);
    }
    let t = now - st.1.unwrap_or(now);
    while st.0.first().is_some_and(|(at, _)| t >= *at) {
        let (_, step) = st.0.remove(0);
        info!("spellsel: script {step} at {t:.1}s");
        script_step(world, &step);
    }
}

/// One scripted step (also uipreview's `spellsel:` steps).
pub fn script_step(world: &mut World, step: &str) {
    let lo = world.get_resource::<ClientLoadout>().cloned().unwrap_or_default();
    let parts: Vec<&str> = step.split(':').collect();
    let num = |i: usize| parts.get(i).and_then(|p| p.parse::<usize>().ok());
    let mut edit: Option<(LoadoutSets, u8)> = None;
    let (learned_list, _) = learned(world.get_resource::<crate::school::SchoolView>());
    {
        let Some(mut state) = world.get_resource_mut::<HlSpellSel>() else { return };
        match parts.first().copied() {
            Some("open") => {
                state.open = true;
                state.held = None;
            }
            Some("close") => state.open = false,
            Some("hold") => {
                let sp = Spell::ALL.into_iter().find(|s| Some(shared::school::spell_key(*s)) == parts.get(1).copied());
                state.held = sp.filter(|s| learned_list.contains(s)).map(Held::List);
                state.focus = sp.map(Focus::Spell);
            }
            Some("slot") => {
                if let (Some(s), Some(k)) = (num(1), num(2))
                    && s < LOADOUT_SETS
                    && k < LOADOUT_SLOTS
                {
                    let (e, h) = slot_click(&lo.sets, state.held, s, k);
                    state.held = h;
                    edit = e.map(|e| (e, lo.active));
                }
            }
            Some("key") => {
                if let (Some(k), Some(sp)) = (num(1).filter(|k| (1..=LOADOUT_SLOTS).contains(k)), state.held.and_then(|h| held_spell(&lo.sets, h))) {
                    let mut sets = lo.sets;
                    place(&mut sets, lo.active as usize, k - 1, sp as u8);
                    state.held = None;
                    edit = Some((sets, lo.active));
                }
            }
            Some("set") => edit = num(1).filter(|n| *n < LOADOUT_SETS).map(|n| (lo.sets, n as u8)),
            Some("clear") => {
                if let (Some(s), Some(k)) = (num(1), num(2))
                    && s < LOADOUT_SETS
                    && k < LOADOUT_SLOTS
                {
                    let mut sets = lo.sets;
                    sets[s][k] = 0;
                    edit = Some((sets, lo.active));
                }
            }
            _ => warn!("spellsel: unknown script step {step}"),
        }
        let open = state.open;
        if let Some(mut b) = world.get_resource_mut::<InputBlocked>() {
            b.0 = open;
        }
    }
    if let Some((sets, active)) = edit {
        if world.contains_resource::<Messages<LoadoutIntent>>() {
            world.write_message(LoadoutIntent(SetLoadout { sets, active }));
        }
        // uipreview has no net to apply the intent: mirror it.
        let offline = !world.contains_resource::<crate::net::NetSettings>();
        if offline && let Some(mut l) = world.get_resource_mut::<ClientLoadout>() {
            l.sets = sets;
            l.active = active;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        world.init_resource::<Messages<LoadoutIntent>>();
        let mut s = Schedule::default();
        s.add_systems((toggle, build, refresh, clicks, keys).chain());
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn assignment_rules() {
        let (a, b, c) = (Spell::Accio as u8, Spell::Glacius as u8, Spell::Incendio as u8);
        let mut sets: LoadoutSets = [[0; 4]; 4];
        sets[0] = [a, b, 0, 0];
        // List spell onto an empty slot.
        let (e, h) = slot_click(&sets, Some(Held::List(Spell::Incendio)), 0, 2);
        assert_eq!(e.unwrap()[0], [a, b, c, 0]);
        assert_eq!(h, None);
        // List spell already in the set: it moves, the displaced spell takes its old slot.
        let (e, _) = slot_click(&sets, Some(Held::List(Spell::Accio)), 0, 1);
        assert_eq!(e.unwrap()[0], [b, a, 0, 0]);
        // Pick up a filled slot, swap within the set.
        let (e, h) = slot_click(&sets, None, 0, 0);
        assert!(e.is_none() && h == Some(Held::Slot(0, 0)));
        let (e, _) = slot_click(&sets, h, 0, 3);
        assert_eq!(e.unwrap()[0], [0, b, 0, a]);
        // Copy to another set.
        let (e, _) = slot_click(&sets, Some(Held::Slot(0, 1)), 2, 0);
        let e = e.unwrap();
        assert_eq!(e[2], [b, 0, 0, 0]);
        assert_eq!(e[0], [a, b, 0, 0]);
        // Empty slot with nothing held: nothing.
        assert_eq!(slot_click(&sets, None, 1, 1), (None, None));
    }

    /// rc148: a spell learned with all 16 slots full. The server leaves the sets alone, so the client's
    /// loadout keeps every slot the player filled; the spell menu lists the new spell as learned (it can
    /// be picked up), and placing it changes only the slot the player chose.
    #[test]
    fn a_spell_learned_with_every_slot_full() {
        let mut lo = ClientLoadout { synced: true, ..Default::default() };
        for (i, s) in DEFAULT_ORDER[..16].iter().enumerate() {
            lo.sets[i / 4][i % 4] = *s as u8;
        }
        let new = DEFAULT_ORDER[16];
        let mut view = crate::school::SchoolView::default();
        view.sync = Some(shared::school::SchoolSync { gated: true, spells: DEFAULT_ORDER[..16].iter().map(|s| shared::school::spell_key(*s).to_owned()).collect(), ..Default::default() });
        assert!(!learned(Some(&view)).0.contains(&new));
        // Learned (the server's "You learned ...!" event and a new `SchoolSync`; no `LoadoutSync`).
        view.sync.as_mut().unwrap().spells.push(shared::school::spell_key(new).to_owned());
        let (list, _) = learned(Some(&view));
        assert!(list.contains(&new), "the spell menu offers it");
        assert!(!lo.allows(new), "not castable until slotted (the server agrees)");
        // The player puts it on set 3, slot 2: that slot only.
        let (e, h) = slot_click(&lo.sets, Some(Held::List(new)), 2, 1);
        let e = e.unwrap();
        assert_eq!(h, None);
        let changed: Vec<(usize, usize)> = (0..LOADOUT_SETS).flat_map(|s| (0..LOADOUT_SLOTS).map(move |k| (s, k))).filter(|&(s, k)| e[s][k] != lo.sets[s][k]).collect();
        assert_eq!(changed, vec![(2, 1)]);
        assert_eq!(e[2][1], new as u8);
        // Key 1-4 placement on the active set does the same.
        let mut sets = lo.sets;
        place(&mut sets, lo.active as usize, 3, new as u8);
        assert_eq!((sets[0][3], sets[0][..3] == lo.sets[0][..3], sets[1..] == lo.sets[1..]), (new as u8, true, true));
    }
}
