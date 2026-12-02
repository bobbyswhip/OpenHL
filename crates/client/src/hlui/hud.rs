//! HL's own HUD (`UI_BP_PhoenixHUDWidget`) bound to our combat state: HL's real placement
//! (bottom-right meters and spell slots) and art, our numbers.
//!
//! - `QuickHealthActions` (HL's health meter + quick potion): `newHealthBar` = our HP,
//!   `quickActionCount` = Wiggenweld potions carried (HL's own `UI_T_WoundCleaning` icon).
//! - `FinisherMeter` (HL's Ancient Magic bar): its `section1..5` progress bars split our
//!   Ancient Magic meter (one section per 20 %), as HL fills one section per charge.
//! - `PCActionRing` (`UI_BP_ActionHUD_PC`): HL's `UI_BP_ActionRingItem` spell slots, one per
//!   spell on our keys (1–9 row, Shift+1–6 row), with HL's spell icons; a slot dims while on
//!   cooldown and turns red when it can't be cast (no mana / meter not full).
//! - Every other HUD element HL places (minimap, quest banners, challenge counters, broom
//!   meters, ...) is hidden until something of ours drives it.
//!
//! The hand-built bars stay for mana and for `OPENHL_HLUI=0` (A/B); the crosshair, banner and
//! enemy bars are unchanged (`net::hud`).

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::*;
use shared::combat::{ANCIENT_MAX, CombatState, Cooldowns, MAX_HEALTH, Spell, Vitals};

use super::HlUi;
use super::build::{HlInstance, HlProgressFill, set_shown, set_text, spawn_widget};
use crate::camera::LocalPlayer;
use crate::inventory::PlayerInventory;
use crate::ui_theme::UiTheme;

pub const HUD: &str = "UI_BP_PhoenixHUDWidget";
pub const SLOT: &str = "UI_BP_ActionRingItem";

/// Combat feel (docs/design/combat-feel.md): HL's ring shows the active spell set's four slots
/// (keys 1-4; Shift+1-4 / d-pad switch sets, `net::combat::ClientLoadout`).
const SLOT_KEYS: [&str; shared::combat::LOADOUT_SLOTS] = ["1", "2", "3", "4"];

/// Ancient Magic is cut from the release: no finisher bar, no prompts.
const ANCIENT_CUT: bool = true;

/// HL's icon name for a spell (`UI_T_<name>` under `/Game/UI/Icons/Spells/`).
pub(crate) fn spell_icon(s: Spell) -> &'static str {
    match s {
        Spell::BasicCast => "spell_basicCast",
        Spell::Stupefy => "stupefy",
        Spell::Expelliarmus => "Expelliarmus",
        Spell::Levioso => "levioso",
        Spell::Accio => "accio",
        Spell::Depulso => "depulso",
        Spell::Incendio => "incendio",
        Spell::Confringo => "confringo",
        Spell::ArrestoMomentum => "arrestomomentum",
        Spell::Glacius => "glacius",
        Spell::Descendo => "Descendo",
        Spell::Diffindo => "diffindo",
        Spell::Bombarda => "expulso",
        Spell::Flipendo => "flipendo",
        Spell::Petrificus => "Petrificus",
        Spell::Disillusionment => "Disillusionment",
        // Spell gameplay (2026-10-15): HL's own icons (`/Game/UI/Icons/Spells/UI_T_*`).
        Spell::Transformation => "spell_transformationoverland",
        Spell::Crucio => "spell_Crucio",
        Spell::Imperio => "imperius",
        Spell::AvadaKedavra => "avadakedavra",
        Spell::Lumos => "Lumos",
        Spell::Reparo => "reparo",
        Spell::WingardiumLeviosa => "wingardium",
        Spell::Evanesco => "Vanishment",
        Spell::Conjuration => "Conjuration",
        _ => "spell_basicCast",
    }
}

#[derive(Resource, Default)]
pub struct HlHud {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    built_scale: f32,
    /// Spell slot widgets: (spell, slot instance, key label text).
    slots: Vec<(Spell, HlInstance, Entity)>,
    /// Each slot icon's HL meter material (`MM_UI_ProgressMeter`: the cooldown fill), once bound.
    meters: Vec<Option<Handle<super::uimat::HlMeterMaterial>>>,
    /// HL's key glyphs replaced the key labels.
    glyphs: bool,
    /// What each slot holds now (the active set; `None` = empty slot).
    shown: Vec<Option<Spell>>,
    /// The "Set N" label beside the ring.
    set_label: Option<Entity>,
    shown_set: u8,
    icons_bound: usize,
    /// HL's quick-action switcher set to the PC page (its children exist a frame after spawn).
    switched: bool,
    /// The spawned HUD widget's holder (its `HlAnimPlayer` plays the HUD's animations).
    holder: Option<Entity>,
    /// HL's minimap view material (bound into `MiniMap/Overland/MinimapBackground`).
    minimap: Option<Handle<super::uimat::HlMinimapMaterial>>,
    /// A rebuild in progress (see [`build`]): the old root, kept alive one frame after its instance
    /// was unpublished, and the new HUD, published one frame after its spawn commands applied.
    retire: Option<Entity>,
    pending: Option<Built>,
}

/// A HUD spawned this frame, published to [`HlHud::instance`] next frame (see [`build`]).
struct Built {
    root: Entity,
    holder: Entity,
    inst: HlInstance,
    scale: f32,
}

/// What [`build`] does this frame (one step of the rebuild state machine).
#[derive(Debug)]
enum Step {
    /// Last frame's build is spawned: publish it.
    Publish,
    /// Published and at the right scale.
    Idle,
    /// The scale changed: unpublish (consumers see no HUD from now on), keep the entities a frame.
    Retire,
    /// Despawn the retired root (nothing refers to it any more), then build the new HUD.
    Despawn(Entity),
    /// No HUD: build one.
    Build,
}

impl HlHud {
    /// One frame of the rebuild (render-128 COLDA, "Entity not yet spawned" 60 ms after the window
    /// cameras came back): a scale change used to despawn the old root and publish the new
    /// instance in the same frame. Systems that had already read the old instance that frame
    /// queued commands against despawned entities, and systems that ran after `build` but before
    /// its spawn commands applied (no sync point: `minimap_icons::update`, `hudextra`) queued
    /// `ChildOf`/inserts on reserved, unspawned ones; whichever buffer applied first panicked.
    /// Now: frame 1 unpublishes and keeps the old entities, frame 2 despawns them and spawns the
    /// new HUD unpublished, frame 3 publishes it (its entities applied in frame 2).
    fn step(&mut self, scale: f32) -> Step {
        if let Some(b) = self.pending.take() {
            self.root = Some(b.root);
            self.holder = Some(b.holder);
            self.inst = Some(b.inst);
            self.built_scale = b.scale;
            return Step::Publish;
        }
        if let Some(r) = self.retire.take() {
            return Step::Despawn(r);
        }
        if self.inst.is_some() {
            if (scale - self.built_scale).abs() > 0.01 {
                self.retire = self.root.take();
                self.inst = None;
                self.holder = None;
                self.slots.clear();
                self.set_label = None;
                self.minimap = None;
                return Step::Retire;
            }
            return Step::Idle;
        }
        Step::Build
    }
}

#[derive(Component)]
struct HlHudRoot;

pub fn register(app: &mut App) {
    app.init_resource::<HlHud>().add_systems(Update, (build, drop_idle_panels, bind_loadout, bind_icons, bind_glyphs, update, error_messages, minimap, hide_under_menus).chain().in_set(crate::net::NetSet));
}

impl HlHud {
    /// HL's HUD as spawned: its holder (the `HlAnimPlayer` for the HUD's animations), the
    /// instance (children by name) and the scale it was built at. For the HUD parts other
    /// modules drive (`hlui::hudextra`).
    pub fn instance(&self) -> Option<(Entity, &HlInstance, f32)> {
        Some((self.holder?, self.inst.as_ref()?, self.built_scale))
    }
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

fn build(
    mut commands: Commands,
    mut hud: ResMut<HlHud>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    me: Query<(), With<LocalPlayer>>,
    win: Query<&Window, With<PrimaryWindow>>,
    children: Query<&Children>,
    mut legacy: Query<&mut Node, With<crate::net::hud::LegacyHudVitals>>,
) {
    if me.is_empty() {
        return;
    }
    ui.request(HUD);
    ui.request(SLOT);
    let (scale, phys) = window_scale(&ui, &win);
    match hud.step(scale) {
        Step::Publish | Step::Idle | Step::Retire => return,
        // Unpublished a frame ago: no system holds its entities any more.
        Step::Despawn(r) => commands.entity(r).try_despawn(),
        Step::Build => {}
    }
    if !theme.settled() || ui.ready(HUD).is_none() || ui.ready(SLOT).is_none() {
        return;
    }
    let root = commands
        .spawn((HlHudRoot, Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(5), Name::new("HL HUD")))
        .id();
    let Some((holder, inst)) = spawn_widget(&mut commands, &ui, &theme, HUD, Some(root), None, scale, phys) else {
        commands.entity(root).try_despawn();
        return;
    };
    hud.minimap = None;
    // Only the elements we drive (HL's error banner stays collapsed until `error_messages`).
    let keep = ["SpellSettingsInvalidationBox", "MeterSettingsInvalidationBox", "UI_BP_ErrorMessage", "MapSettingsElements"];
    for group in ["TickWhenHidden", "NoTickWhenHidden"] {
        let Some(g) = inst.get(group) else { continue };
        let Some(bp) = inst.classes.first().map(|c| c.1.clone()) else { continue };
        let Some(gi) = bp.find(group) else { continue };
        for &c in &bp.widgets[gi].children {
            let name = &bp.widgets[c].name;
            if !keep.contains(&name.as_str())
                && let Some(e) = inst.get(name)
            {
                set_shown(&mut commands, e, false);
            }
        }
        let _ = g;
    }
    for hide in ["OutOfArea", "QuickHealthActions/arrow_1", "QuickHealthActions/arrow_2", "QuickHealthActions/arrow_3", "QuickHealthActions/LowHealthAlert", "QuickHealthActions/PotionHighlight", "PCActionRing/callouts", "PCActionRing/fxCanvas", "PCActionRing/groupNotification", "QuickHealthActions/HealthIncreaseTag", "QuickHealthActions/Glow", "FinisherMeter/ComboPanel", "FinisherMeter"] {
        if let Some(e) = inst.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    let _ = &children;
    // Our spell rows in HL's slot widgets, replacing HL's four.
    if let Some(row) = inst.get("PCActionRing/HorizontalBox_529") {
        commands.entity(row).despawn_children();
        // Lifted clear of HL's meters below; HL's own four slots, bound to the active set.
        let col = commands.spawn((Node { flex_direction: FlexDirection::Column, align_items: AlignItems::End, row_gap: px(6.0 * scale), top: px(-150.0 * scale), ..default() }, ChildOf(row))).id();
        let size = 74.0 * 0.9;
        hud.set_label = Some(commands.spawn((theme.text("Set 1", 13.0 * scale, theme.gold, crate::ui_theme::FontRole::Header), ChildOf(col))).id());
        hud.shown.clear();
        hud.meters.clear();
        hud.glyphs = false;
        hud.shown_set = u8::MAX;
        {
            let r = commands.spawn((Node { flex_direction: FlexDirection::Row, column_gap: px(10.0 * scale), ..default() }, ChildOf(col))).id();
            for (spell, key) in SLOT_KEYS.iter().map(|k| (Spell::BasicCast, *k)) {
                let cell = commands.spawn((Node { width: px(size * scale), height: px(size * scale), ..default() }, ChildOf(r))).id();
                let holder = Node { width: percent(100), height: percent(100), ..default() };
                let Some((_, s)) = spawn_widget(&mut commands, &ui, &theme, SLOT, Some(cell), Some(holder), scale * 0.9, phys) else { continue };
                // The key: HL's glyph once loaded (`bind_glyphs`), its name until then. The
                // cooldown is HL's own meter material on the icon (`bind_icons`).
                let shade = commands
                    .spawn((
                        theme.text(key, 13.0 * scale, theme.gold, crate::ui_theme::FontRole::Header),
                        Node { position_type: PositionType::Absolute, left: px(-2.0 * scale), top: px(-4.0 * scale), width: px(24.0 * scale), height: px(24.0 * scale), ..default() },
                        ZIndex(6),
                        ChildOf(cell),
                    ))
                    .id();
                for hide in ["itemMeter", "fresnelBorder", "TempItem", "SelectedHighlight"] {
                    if let Some(e) = s.get(hide) {
                        set_shown(&mut commands, e, false);
                    }
                }
                hud.slots.push((spell, s, shade));
                hud.shown.push(None);
                hud.meters.push(None);
            }
        }
    }
    for mut n in &mut legacy {
        n.display = Display::None;
    }
    // Published next frame (`step`), once this frame's spawn commands have applied. The slot
    // widgets are used by this module's own chain only (sync points between), so they bind now.
    hud.pending = Some(Built { root, holder, inst, scale });
    hud.icons_bound = 0;
    hud.switched = false;
}

/// The active set into the slots (on a set switch or a loadout change).
fn bind_loadout(mut commands: Commands, mut hud: ResMut<HlHud>, loadout: Option<Res<crate::net::combat::ClientLoadout>>, mut texts: Query<&mut Text>) {
    // Absent in `uipreview` (no combat / net plugins): the slots keep their authored look.
    let Some(loadout) = loadout else { return };
    if hud.slots.is_empty() {
        return;
    }
    let set = loadout.active_set();
    if hud.shown.iter().copied().eq(set.iter().copied()) && hud.shown_set == loadout.active {
        return;
    }
    hud.shown_set = loadout.active;
    if let Some(mut t) = hud.set_label.and_then(|e| texts.get_mut(e).ok()) {
        t.0 = format!("Set {}", loadout.active + 1);
    }
    let hud = &mut *hud;
    for (i, (spell, s, _)) in hud.slots.iter_mut().enumerate() {
        let want = set.get(i).copied().flatten();
        hud.shown[i] = want;
        *spell = want.unwrap_or(Spell::BasicCast);
        if let Some(e) = s.get("itemIcon") {
            set_shown(&mut commands, e, want.is_some());
        }
    }
    hud.icons_bound = 0;
    if !loadout.note.is_empty() {
        debug!("hud: spell sets ({})", loadout.note);
    }
}

/// HL's per-spell meter art (`UI_T_spellmeter_<Spell>_Overlay`, what `MI_UI_ActionItemIcon`
/// takes as `MeterTexture`); spells HL has none for use their spell icon.
fn meter_texture(s: Spell) -> Option<&'static str> {
    Some(match s {
        Spell::Accio => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Accio_Overlay",
        Spell::ArrestoMomentum => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_ArrestoMomentum_Overlay",
        Spell::Bombarda => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Bombarda_Overlay",
        Spell::Confringo => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Confringo_Overlay",
        Spell::Depulso => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Depulso_Overlay",
        Spell::Descendo => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Descendo_Overlay",
        Spell::Diffindo => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Diffindo_Overlay",
        Spell::Disillusionment => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Disillusionment_Overlay",
        Spell::Expelliarmus => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Expelliarmus_Overlay",
        Spell::Flipendo => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Flipendo_Overlay",
        Spell::Glacius => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Glacius_Overlay",
        Spell::Incendio => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Incendio_Overlay",
        Spell::Levioso => "/Game/UI/Icons/Spells/SpellMeters/UI_T_spellmeter_Levioso_Overlay",
        _ => return None,
    })
}

/// Each slot's icon as HL draws it: `MM_UI_ProgressMeter` over the spell's meter art (the
/// cooldown fills it from HL's spell-path gradient, with HL's ripple line on the edge).
fn bind_icons(mut commands: Commands, mut hud: ResMut<HlHud>, mut ui: ResMut<HlUi>, mut mats: ResMut<Assets<super::uimat::HlMeterMaterial>>) {
    let filled = hud.shown.iter().filter(|s| s.is_some()).count();
    if hud.slots.is_empty() || hud.icons_bound == filled {
        return;
    }
    let names: Vec<&str> = hud.shown.iter().flatten().map(|s| spell_icon(*s)).collect();
    ui.request_icons(names.iter().copied());
    let mut paths: Vec<&str> = hud.shown.iter().flatten().filter_map(|s| meter_texture(*s)).collect();
    paths.extend([super::uimat::METER_PATH_TEX, super::uimat::METER_RIPPLE_TEX]);
    ui.request_images(paths.iter().copied());
    let (Some((path, _)), Some((ripple, _))) = (ui.image(super::uimat::METER_PATH_TEX), ui.image(super::uimat::METER_RIPPLE_TEX)) else { return };
    let mut bound = 0;
    let hud = &mut *hud;
    for (i, ((_, s, _), spell)) in hud.slots.iter().zip(&hud.shown).enumerate() {
        let Some(spell) = spell else { continue };
        let img = meter_texture(*spell).and_then(|p| ui.image(p).map(|(h, _)| h)).or_else(|| ui.icon(spell_icon(*spell)));
        let (Some(img), Some(e)) = (img, s.get("itemIcon")) else { continue };
        let existing = hud.meters[i].clone().filter(|h| mats.contains(h));
        if let Some(h) = existing {
            if let Some(mut m) = mats.get_mut(&h) {
                m.meter = img;
            }
        } else {
            let h = mats.add(super::uimat::HlMeterMaterial { params: super::uimat::MeterParams::action_icon(), meter: img, path: path.clone(), ripple: ripple.clone() });
            commands.entity(e).remove::<ImageNode>().insert(MaterialNode(h.clone()));
            hud.meters[i] = Some(h);
        }
        bound += 1;
    }
    hud.icons_bound = bound;
}

/// HL's key glyphs (`UI_T_cbi_Keyboard_<N>`) in place of the slot key labels.
fn bind_glyphs(mut commands: Commands, mut hud: ResMut<HlHud>, mut ui: ResMut<HlUi>) {
    if hud.glyphs || hud.slots.is_empty() || !super::build::keys_ready(&mut ui, &SLOT_KEYS) {
        return;
    }
    hud.glyphs = true;
    for ((_, _, label), key) in hud.slots.iter().zip(SLOT_KEYS) {
        if let Some(img) = ui.icon(&super::build::key_icon_id(key)) {
            if let Ok(mut ec) = commands.get_entity(*label) {
                ec.remove::<Text>().insert(ImageNode::new(img));
            }
        }
    }
}

/// A progress bar widget's fill (0..=1).
pub(crate) fn set_progress(commands: &mut Commands, bar: Entity, children: &Query<&Children>, fills: &Query<&Node, With<HlProgressFill>>, pct: f32) {
    let Ok(kids) = children.get(bar) else { return };
    for c in kids.iter() {
        if let Ok(n) = fills.get(c) {
            let want = percent(pct.clamp(0.0, 1.0) * 100.0);
            if n.width != want {
                commands.entity(c).entry::<Node>().and_modify(move |mut n| n.width = want);
            }
        }
    }
}

fn update(
    mut commands: Commands,
    mut hud: ResMut<HlHud>,
    me: Query<(&Vitals, &Cooldowns, &CombatState), With<LocalPlayer>>,
    timeline: Option<Res<LocalTimeline>>,
    inv: Res<PlayerInventory>,
    children: Query<&Children>,
    fills: Query<&Node, With<HlProgressFill>>,
    mut mats: ResMut<Assets<super::uimat::HlMeterMaterial>>,
    mut last: Local<(i32, i32, u32, Vec<bool>)>,
    school: Option<Res<crate::school::SchoolView>>,
) {
    if !hud.switched
        && let Some(sw) = hud.inst.as_ref().and_then(|i| i.get("QuickActionsSwitcher"))
        && children.get(sw).is_ok_and(|c| c.len() >= 2)
    {
        super::anim::set_switcher(&mut commands, &children, sw, 1);
        hud.switched = true;
    }
    let hud = &*hud;
    let Some(inst) = &hud.inst else { return };
    let Ok((v, cd, st)) = me.single() else { return };
    let max_hp = school.as_deref().map_or(MAX_HEALTH.get(), |s| s.max_health());
    let hp = (v.hp / max_hp * 1000.0) as i32;
    let am = (v.ancient / ANCIENT_MAX * 1000.0) as i32;
    let potions = inv.items.iter().find(|s| s.id == "WoundCleaning").map_or(0, |s| s.qty);
    if hp != last.0
        && let Some(bar) = inst.get("QuickHealthActions/newHealthBar")
    {
        set_progress(&mut commands, bar, &children, &fills, v.hp / max_hp);
    }
    // Ancient Magic is cut from the release (owner 2026-10-06; the server refuses its casts): HL's
    // finisher bar stays hidden (built above), so it isn't driven.
    if am != last.1 && !ANCIENT_CUT {
        // HL's finisher bar: five sections, each one charge.
        let frac = (v.ancient / ANCIENT_MAX).clamp(0.0, 1.0) * 5.0;
        for k in 1..=5 {
            let fill = (frac - (k - 1) as f32).clamp(0.0, 1.0);
            if let Some(sec) = inst.get(&format!("FinisherMeter/section{k}")) {
                set_shown(&mut commands, sec, true);
            }
            if let Some(bar) = inst.get(&format!("FinisherMeter/section{k}/meter")) {
                set_progress(&mut commands, bar, &children, &fills, fill);
            }
        }
    }
    if (potions != last.2 || *last == Default::default())
        && let Some(t) = inst.get("QuickHealthActions/quickActionCount")
    {
        set_text(&mut commands, t, potions.to_string());
    }
    *last = (hp, am, potions, std::mem::take(&mut last.3));
    // Spell slots: cooldown shade height, red tint when not castable.
    let tick = timeline.map_or(0, |t| t.tick().0);
    if last.3.len() != hud.slots.len() {
        last.3 = vec![true; hud.slots.len()];
    }
    for (i, (spell, _, _)) in hud.slots.iter().enumerate() {
        let Some(h) = hud.meters.get(i).and_then(|h| h.as_ref()) else { continue };
        if hud.shown.get(i).copied().flatten().is_none() {
            continue;
        }
        // HL's meter: Amount = how far the cooldown has recovered (full = ChargedColor).
        let left = crate::net::combat::cooldown_left(cd, *spell, tick).max(if cd.global_ready > tick { 0.15 } else { 0.0 });
        let amount = (1.0 - left).clamp(0.0, 1.0);
        // School life: a spell not learned in class yet is greyed out (the server refuses it).
        let learned = school.as_deref().is_none_or(|s| s.knows(*spell));
        let usable = learned && st.can_cast(tick) && v.mana >= shared::combat::mana_cost(*spell);
        let colour = if !learned { Vec4::new(0.25, 0.25, 0.25, 0.6) } else if usable { Vec4::ONE } else { Vec4::new(0.9, 0.35, 0.3, 1.0) };
        // Only touch the asset when something changed (a mutable borrow re-uploads it).
        if mats.get(h).is_some_and(|m| (m.params.state.x - amount).abs() > 1e-3 || m.params.meter_color != colour)
            && let Some(mut m) = mats.get_mut(h)
        {
            m.params.state.x = amount;
            m.params.meter_color = colour;
        }
    }
}

/// Refused casts, stuns and disarms in HL's own centre error banner (`UI_BP_ErrorMessage`,
/// `ShowErrorMessage`), in place of the hand-built banner text (authenticity pass; the
/// knocked-out countdown stays in `net::hud`).
fn error_messages(
    mut commands: Commands,
    hud: Res<HlHud>,
    cc: Option<Res<crate::net::combat::CombatClient>>,
    timeline: Option<Res<LocalTimeline>>,
    me: Query<&CombatState, With<LocalPlayer>>,
    mut players: Query<&mut super::anim::HlAnimPlayer>,
    mut last: Local<(f32, bool, bool)>,
) {
    let (Some(inst), Some(holder)) = (&hud.inst, hud.holder) else { return };
    let tick = timeline.map_or(0, |t| t.tick().0);
    let (stunned, disarmed) = me.single().map_or((false, false), |st| (st.stunned(tick) && !st.knocked_out(tick), st.disarm_until > tick));
    let mut msg = None;
    if let Some((_, why, at)) = cc.as_ref().and_then(|c| c.last_denied.as_ref())
        && *at != last.0
    {
        last.0 = *at;
        msg = Some(why.clone());
    }
    if stunned && !last.1 {
        msg = Some("Stunned".to_owned());
    }
    if disarmed && !last.2 {
        msg = Some("Disarmed!".to_owned());
    }
    last.1 = stunned;
    last.2 = disarmed;
    let Some(msg) = msg else { return };
    if let Some(b) = inst.get("UI_BP_ErrorMessage") {
        set_shown(&mut commands, b, true);
    }
    if let Some(t) = inst.get("UI_BP_ErrorMessage/errorMessage") {
        set_text(&mut commands, t, msg);
    }
    if let Some(i) = inst.get("UI_BP_ErrorMessage/ErrorImage") {
        set_shown(&mut commands, i, false);
    }
    error_backdrop(&mut commands, inst);
    if let Ok(mut p) = players.get_mut(holder) {
        p.play(inst, "UI_BP_ErrorMessage/ShowErrorMessage", false);
    }
}

/// rc166-walk (coordinator-approved): the centre error banner's text gets the hint's dark backdrop (black at 55 %), so
/// refusals ("You haven't learned Lumos yet", "Stunned", a refused cast) read over a bright floor as the hint does; it
/// was bare small text over the world. One place for every caller. `OPENHL_ERROR_BACKDROP=0`: bare text, as before.
pub fn error_backdrop(commands: &mut Commands, inst: &super::build::HlInstance) {
    if !shared::social::env_on("OPENHL_ERROR_BACKDROP") {
        return;
    }
    if let Some(t) = inst.get("UI_BP_ErrorMessage/errorMessage") {
        super::build::ensure_backdrop(commands, t, ERROR_BACKDROP, None);
    }
}

/// [`error_backdrop`]'s colour: the hint's (`hints::hint_backdrop`).
pub const ERROR_BACKDROP: Color = Color::srgba(0.0, 0.0, 0.0, 0.55);

/// The minimap's uv span across the map node: ~200 m of the 8 km overland map (was ~245 m;
/// owner: "small").
pub(crate) const MINIMAP_SPAN: f32 = 0.025;
/// The same window in world metres (half of it), for the 3D map scene's minimap view.
const MINIMAP_HALF_M: f32 = MINIMAP_SPAN * 2048.0 * 3.98 * 0.5;
/// The map's round edge in `mapHolder`'s uv: HL's trim ring (`UI_T_HUD_MiniMap_TrimBorder`,
/// radius 0.406 of the 282-unit widget = 0.42 of the 272-unit holder). HL clips the map at the
/// ring; drawn out to the holder's edge it spilled past the frame as a dim halo (ui-10).
pub(crate) const MINIMAP_EDGE: f32 = 0.42;
const MINIMAP_EDGE_SOFT: f32 = 0.012;
/// Brightness gain and saturation for the minimap's 3D picture (`minimap.wgsl` `look`): the
/// papercraft scene is drawn unlit from its painted base colour, which reads darker than
/// HL's lit map at minimap size (owner: "dark").
const MINIMAP_LOOK: Vec4 = Vec4::new(1.3, 1.15, 0.0, 0.0);

/// HL's HUD minimap (`UI_BP_MiniMap`, bottom left): its round window, frame and player blip,
/// showing HL's 3D papercraft overland map around us (the full map's scene, filmed from above by
/// `map3d`'s minimap view), camera-forward up. Until that scene is up it shows HL's painted 2D
/// minimap art (`hlui::map`'s calibration). Inside the castle's tile it shows HL's floor plan for
/// the player's floor instead (`hlui::mapdata::floor_at`).
/// Hidden inside dungeons (HL shows a dungeon minimap there that we don't build yet).
///
/// (HL's own overland minimap material samples `UI_T_MiniMap_Overland_8192_D`, a virtual
/// texture; `hlassets::decode::texture::decode_virtual` reads it, but its painting is an older
/// world layout: HL's fast-travel points fall in the sea on it. Not usable.)
fn minimap(
    mut commands: Commands,
    mut hud: ResMut<HlHud>,
    mut ui: ResMut<HlUi>,
    mut mats: ResMut<Assets<super::uimat::HlMinimapMaterial>>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    cam: Query<&crate::camera::OrbitCam>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    mut m3: ResMut<super::map3d::Map3d>,
    data: Res<super::mapdata::MapData>,
    mut shown: Local<Option<bool>>,
    time: Res<Time<Real>>,
    mut dump: Local<(f32, bool)>,
) {
    let Some(inst) = hud.inst.clone() else {
        m3.mini = None;
        return;
    };
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    if *shown != Some(overland) {
        *shown = Some(overland);
        if let Some(m) = inst.get("MiniMap") {
            set_shown(&mut commands, m, overland);
        }
        for name in ["MiniMap/Player", "MiniMap/Frame"] {
            if let Some(e) = inst.get(name) {
                set_shown(&mut commands, e, true);
            }
        }
    }
    if !overland {
        m3.mini = None;
        return;
    }
    let (Ok(me), Ok(cam)) = (me.single(), cam.single()) else { return };
    let ue = super::map::bevy_to_ue(me.translation(), super::map::origin(&ws));
    let center = super::map::ue_to_map(ue);
    let fwd = Vec2::new(-cam.yaw.sin(), -cam.yaw.cos());
    // HL's 3D map scene, filmed around us (map3d renders it into a square target, forward up).
    use super::map3d::{MapScene, MiniView};
    let scene = MapScene::Overland;
    // Inside HL's castle tile: HL's floor plan for the floor we stand on
    // (`UI_DT_MiniMapNHogwartsLevelData`, tiles `UI_T_MapMini_Hogwarts_Level_NN_D`).
    let z = (me.translation().y - shared::movement::FLOAT_HEIGHT) * 100.0 + super::map::origin(&ws)[2];
    let floor = super::mapdata::hog_uv(ue).zip(data.floor_at(z));
    let floor_tex = floor.and_then(|(uv, n)| {
        let path = super::mapdata::hog_floor_tile(n);
        ui.request_images([path.as_str()]);
        ui.image(&path).map(|(h, _)| (uv, h))
    });
    let three_d = m3.ready(scene) && floor_tex.is_none();
    let mini = three_d.then(|| MiniView { scene, focus: super::map::world_to_stage(&m3, scene, ue).xz(), fwd, half_span: MINIMAP_HALF_M * 100.0 * super::map::cal(scene).scale.x * 0.01 });
    if m3.mini != mini {
        m3.mini = mini;
    }
    let target = m3.mini_target.clone().filter(|_| three_d);
    let flat = ui.image(super::map::OVERLAND_TEX).map(|i| i.0);
    let (view, span, tex) = match (&floor_tex, &target) {
        (Some((uv, h)), _) => (Vec4::new(uv.x, uv.y, fwd.x, fwd.y), Vec4::new(MINIMAP_HALF_M * 2.0 * 100.0 / super::mapdata::HOG_TILE_SIZE, MINIMAP_EDGE_SOFT, 0.0, MINIMAP_EDGE), Some(h.clone())),
        // The window-sized target: its full height, a square of its width (span.z = h / w).
        (None, Some(t)) => (Vec4::new(0.5, 0.5, 0.0, -1.0), Vec4::new(1.0, MINIMAP_EDGE_SOFT, 1.0 / m3.mini_aspect.max(0.1), MINIMAP_EDGE), Some(t.clone())),
        (None, None) => (Vec4::new(center.x, center.y, fwd.x, fwd.y), Vec4::new(MINIMAP_SPAN, MINIMAP_EDGE_SOFT, 0.0, MINIMAP_EDGE), flat),
    };
    let target = tex;
    // The lift is for the papercraft scene only (HL's floor plans / 2D art are drawn as they are).
    let look = if three_d && floor_tex.is_none() { MINIMAP_LOOK } else { Vec4::ZERO };
    // Test evidence that doesn't depend on what covers the HUD: `OPENHL_MINIMAP_DUMP=<png>` saves
    // the minimap's own picture (the map camera's target) once it has been live for 3 s.
    if floor_tex.is_some() && std::env::var_os("OPENHL_MINIMAP_DUMP").is_some() && !DUMP_FLOOR_NOTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        info!("hud: minimap dump waits: inside the castle the minimap shows HL's floor plan, not the 3D view");
    }
    if !dump.1
        && floor_tex.is_none()
        && let Some(t) = m3.mini_target.clone().filter(|_| three_d)
        && let Ok(path) = std::env::var("OPENHL_MINIMAP_DUMP")
    {
        dump.0 += time.delta_secs();
        // Only on a frame the (throttled) minimap camera renders: a capture between renders
        // came out black.
        if dump.0 > 3.0 && m3.rendering {
            dump.1 = true;
            info!("hud: minimap view dumped -> {path}");
            commands.spawn(bevy::render::view::screenshot::Screenshot::image(t)).observe(bevy::render::view::screenshot::save_to_disk(path));
        }
    }
    match hud.minimap.clone() {
        Some(h) => {
            let stale = mats.get(&h).is_some_and(|m| m.view.distance_squared(view) > 1e-10 || m.span != span || m.look != look || target.as_ref().is_some_and(|t| *t != m.map));
            if stale && let Some(mut m) = mats.get_mut(&h) {
                m.view = view;
                m.span = span;
                m.look = look;
                if let Some(t) = &target {
                    m.map = t.clone();
                }
            }
        }
        None => {
            ui.request_images([super::map::OVERLAND_TEX]);
            // HL's own map image there (`Overland/MinimapBackground`) has no brush size of its own
            // (native code sizes and fills it), so the view is our own node filling HL's map
            // holder; HL's placeholder art over it (`defaultMapImage`) is hidden, and so is
            // `PathImage` (z 12, over the map): native code paints the quest path into it with
            // `UI_M_MinimapPath`; its authored brush (`UI_T_MiniMap_Natty`, a 32 px "N" badge)
            // is only a designer placeholder and stretched across the window it hid the map
            // (testqueue authentic-2).
            if let (Some((tex, _)), Some(holder)) = (ui.image(super::map::OVERLAND_TEX), inst.get("MiniMap/mapHolder")) {
                let h = mats.add(super::uimat::HlMinimapMaterial { view, span, look, map: target.clone().unwrap_or(tex) });
                commands.spawn((
                    Name::new("HL minimap view"),
                    Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() },
                    MaterialNode(h.clone()),
                    ZIndex(1),
                    ChildOf(holder),
                ));
                for hide in ["MiniMap/defaultMapImage", "MiniMap/Overland", "MiniMap/PathImage"] {
                    if let Some(e) = inst.get(hide) {
                        set_shown(&mut commands, e, false);
                    }
                }
                info!("hud: HL minimap view bound ({})", super::map::OVERLAND_TEX);
                hud.minimap = Some(h);
            }
        }
    }
}

/// HL HUD panels that nothing in our game drives (no broom races, combo helper, quest banners,
/// mount HUD, duel techniques, special-item or owl-mail toasts). HL keeps them collapsed until
/// native code needs one; here they would only cost layout/extract every frame (~1.0k of the
/// HUD's ~3.1k nodes, render lead's render-79 churn line), so they are despawned once per HUD
/// build. Name lookups for them then miss (every user is guarded). `UI_BP_BroomHUD` stays: it
/// is driven (`hudextra::broom_hud`) and collapsed off the broom.
pub(crate) const IDLE_PANELS: [&str; 7] = ["UI_BP_BroomRaceHUD", "ComboHelperHud", "UI_BP_MissionBanner_New", "MountHUD", "DuelTechniquesHUD", "AsyncSpecialItemNotification", "OwlMailNotification"];

fn drop_idle_panels(mut commands: Commands, hud: Res<HlHud>, mut done: Local<Option<Entity>>) {
    let Some((holder, inst, _)) = hud.instance() else { return };
    if *done == Some(holder) {
        return;
    }
    *done = Some(holder);
    let mut n = 0;
    for name in IDLE_PANELS {
        if let Some(e) = inst.get(name) {
            commands.queue(move |w: &mut World| {
                if let Ok(ew) = w.get_entity_mut(e) {
                    ew.despawn();
                }
            });
            n += 1;
        }
    }
    info!("hud: dropped {n} idle HL panels");
}

/// HL hides its HUD while a menu screen (shop, gear, the school's `[` / `]` field-guide page) is up.
fn hide_under_menus(
    hud: Res<HlHud>,
    vendor: Res<super::vendor::HlVendorUi>,
    inv: Res<super::inventory::HlInventoryUi>,
    spells: Option<Res<super::spellsel::HlSpellSel>>,
    school: Option<Res<crate::school::ui::SchoolUi>>,
    trade: Option<Res<super::trade::TradeView>>,
    mut q: Query<&mut Visibility, With<HlHudRoot>>,
) {
    let Some(root) = hud.root else { return };
    // The trade window too: its key hints sit where the HUD's bottom-right meters are.
    let menu = vendor.open || inv.open || spells.is_some_and(|s| s.open) || school.is_some_and(|s| s.page_open()) || trade.is_some_and(|t| t.open());
    let want = if menu { Visibility::Hidden } else { Visibility::Inherited };
    if let Ok(mut v) = q.get_mut(root)
        && *v != want
    {
        *v = want;
    }
}


static DUMP_FLOOR_NOTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    /// rc166-walk: the centre error banner's text gets the hint's dark backdrop.
    #[test]
    fn the_error_banner_text_has_a_dark_backdrop() {
        let mut world = World::new();
        let t = world.spawn(Node::default()).id();
        let inst = super::super::build::HlInstance { path: "UI_BP_PhoenixHUDWidget".into(), names: [("UI_BP_ErrorMessage/errorMessage".to_owned(), t)].into_iter().collect(), classes: vec![] };
        let mut queue = bevy::ecs::world::CommandQueue::default();
        let mut commands = Commands::new(&mut queue, &world);
        error_backdrop(&mut commands, &inst);
        queue.apply(&mut world);
        assert_eq!(world.get::<BackgroundColor>(t).map(|b| b.0), Some(ERROR_BACKDROP));
    }

    /// The minimap system (now also driving `map3d`'s minimap view) initialises without access
    /// conflicts.
    #[test]
    fn drop_idle_panels_initialises() {
        let mut world = World::new();
        world.init_resource::<HlHud>();
        let mut s = Schedule::default();
        s.add_systems(drop_idle_panels);
        s.initialize(&mut world).unwrap();
        s.run(&mut world);
    }

    /// rc107: the HUD (minimap, health, spell bar, compass) hides under the school's `[` / `]` page as under the
    /// gear and shop screens, and comes back when it closes.
    #[test]
    fn hud_hides_under_the_school_pages() {
        let mut world = World::new();
        let root = world.spawn((HlHudRoot, Visibility::Inherited)).id();
        world.insert_resource(HlHud { root: Some(root), ..default() });
        world.init_resource::<super::super::vendor::HlVendorUi>();
        world.init_resource::<super::super::inventory::HlInventoryUi>();
        world.init_resource::<crate::school::ui::SchoolUi>();
        let mut s = Schedule::default();
        s.add_systems(hide_under_menus);
        let mut step = |w: &mut World, tt: bool, cup: bool| {
            let mut ui = w.resource_mut::<crate::school::ui::SchoolUi>();
            (ui.show_timetable, ui.show_cup) = (tt, cup);
            ui.panel = if tt || cup { vec!["Year 7 timetable".into()] } else { vec![] };
            s.run(w);
            *w.get::<Visibility>(root).unwrap()
        };
        assert_eq!(step(&mut world, false, false), Visibility::Inherited, "no page: shown");
        assert_eq!(step(&mut world, true, false), Visibility::Hidden, "record page: hidden");
        assert_eq!(step(&mut world, false, false), Visibility::Inherited, "closed: back");
        assert_eq!(step(&mut world, false, true), Visibility::Hidden, "cup page: hidden");
        // `]` before the standings arrive: no page drawn, so the HUD stays.
        world.resource_mut::<crate::school::ui::SchoolUi>().panel.clear();
        s.run(&mut world);
        assert_eq!(*world.get::<Visibility>(root).unwrap(), Visibility::Inherited, "no page: shown");
        // An open trade window hides it as well.
        let mut t = super::super::trade::TradeView::default();
        t.sync.phase = shared::trade::TradePhase::Open;
        world.insert_resource(t);
        s.run(&mut world);
        assert_eq!(*world.get::<Visibility>(root).unwrap(), Visibility::Hidden, "trade: hidden");
    }

    #[test]
    fn minimap_initialises() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(minimap);
        s.initialize(&mut world).unwrap();
    }

    fn empty_inst() -> HlInstance {
        HlInstance { path: String::new(), names: Default::default(), classes: vec![] }
    }

    /// render-128 COLDA: a rebuild (DPI scale change) takes three frames, and the instance is
    /// unpublished for two of them, so no system can queue a command against a despawned old
    /// entity or a reserved, not-yet-spawned new one.
    #[test]
    fn rebuild_unpublishes_for_two_frames() {
        let mut world = World::new();
        let mut hud = HlHud::default();
        assert!(matches!(hud.step(1.0), Step::Build));
        let (root, holder) = (world.spawn_empty().id(), world.spawn_empty().id());
        hud.pending = Some(Built { root, holder, inst: empty_inst(), scale: 1.0 });
        assert!(hud.instance().is_none(), "unpublished until the next frame");
        assert!(matches!(hud.step(1.0), Step::Publish));
        assert_eq!(hud.instance().map(|i| i.0), Some(holder));
        assert_eq!(hud.root, Some(root));
        assert!(matches!(hud.step(1.0), Step::Idle));
        assert!(matches!(hud.step(1.005), Step::Idle), "within the scale tolerance");
        // Frame 1 of a rebuild: unpublish; the old entities stay for commands already queued.
        assert!(matches!(hud.step(0.5), Step::Retire));
        assert!(hud.instance().is_none() && hud.root.is_none() && hud.slots.is_empty());
        // Frame 2: despawn the old root, then build the new one (unpublished).
        assert!(matches!(hud.step(0.5), Step::Despawn(e) if e == root));
        // Frame 3 would publish the pending build; without one, build again.
        assert!(matches!(hud.step(0.5), Step::Build));
    }

    /// The mechanism behind COLDA's panic, in bevy_ecs terms: a `ChildOf` whose parent was
    /// reserved by another command buffer that has not applied yet fails at apply time
    /// ("Entity not yet spawned"), through the default (panicking) error handler.
    #[test]
    #[should_panic(expected = "not yet spawned")]
    fn child_of_a_reserved_parent_panics_when_applied_first() {
        use bevy::ecs::world::CommandQueue;
        let mut world = World::new();
        let mut spawn_q = CommandQueue::default();
        let parent = Commands::new(&mut spawn_q, &world).spawn_empty().id();
        let mut child_q = CommandQueue::default();
        Commands::new(&mut child_q, &world).spawn(ChildOf(parent));
        // The child's buffer applies before the parent's spawn (the order COLDA hit).
        child_q.apply(&mut world);
        spawn_q.apply(&mut world);
    }
}
