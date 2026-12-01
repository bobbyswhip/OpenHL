//! HL's own combat widgets, bound to our server state (docs/design/authenticity-audit.md). They
//! replace the hand-built overhead bars, crosshair and name tags (`net::hud`, `net::avatar`,
//! which keep theirs only for `OPENHL_HLUI=0`).
//!
//! - **Enemy callout** (`UI_BP_EnemyCallout`, HL's over-the-head enemy UI): HL's level triangle,
//!   the enemy's HL name (`EnemyID` → HL's string table) and HL's shimmering health bar
//!   (`UI_BP_FancyEnemyHealthBar` with its real material, [`super::uimat`]), with the trailing
//!   "ghost" of recent damage. Shown, like HL, once the enemy is in a fight or hurt; HL's
//!   `Intro` / `Outro_Erode` animations on show / defeat. Bosses get the boss meter instead.
//! - **Boss meter** (`UI_BP_HUD_BossMeter`, top centre): HL's name plate, level box, health
//!   meter and `ShowBossHealthMeter` animation for the nearest engaged named boss.
//! - **Damage numbers** (`UI_BP_DamageIndicator`): HL's number + `Damage` animation over an
//!   enemy that loses health.
//! - **Reticle** (`UI_BP_Reticule`'s `Primary`, HL's `UI_T_Aim`) at the screen centre while
//!   aiming, and the **lock-on reticle** (`UI_BP_AimLock_Reticule`: HL's lock rings, plus its red
//!   dot on a hard lock) on the target `net::lockon::LockOn` picked (combat feel owns *who*).
//! - **Attack telegraph**: HL's attack-indicator Niagara (`VFX_NS_AttackInd_Enemy`, red
//!   `_Unblock` when Protego can't stop it) over an enemy starting an attack and over the caster
//!   of every bolt in `net::lockon::Threats`.
//! - **Player name plates** (`UI_BP_CreatureCallout`'s name border, HL's own callout plate):
//!   other players' names over their heads. HL is single-player and has no player plate; this
//!   is the closest real HL art, with the creature status / health / level parts collapsed.
//!   Players never get bars (players are players). Social pass (`shared::groups::Nameplate`): the
//!   name in its house colour with the chosen title ("Ada, Mentor"), HL's house crest in the
//!   callout's icon slot, and a Dark-flagged player marked with HL's enemy level triangle and their
//!   Combat Level ([`apply_plate`]; `OPENHL_NAMEPLATES=0`: the plain name).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use shared::combat::{CombatState, PlayerId, Vitals};
use shared::enemy::{CS_UNBLOCKABLE, Creature, CreatureState, Phase};
use shared::appearance::House;
use shared::groups::Nameplate;
use shared::net::{Npc, PlayerName};

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, HlProgressFill, set_shown, set_text, set_tint, spawn_widget};
use super::uimat::{HealthBarLook, HlHealthBarMaterial, bind_health_bar};
use super::world::{Anchored, HlWorldWidget};
use crate::net::RenderTick;
use crate::net::avatar::RemoteAvatar;
use crate::ui_theme::UiTheme;

pub const CALLOUT: &str = "UI_BP_EnemyCallout";
pub const BOSS: &str = "UI_BP_HUD_BossMeter";
pub const TARGET: &str = "UI_BP_NPCHealthMeter";
pub const DAMAGE: &str = "UI_BP_DamageIndicator";
pub const RETICLE: &str = "UI_BP_Reticule";
pub const LOCK: &str = "UI_BP_AimLock_Reticule";
pub const PLATE: &str = "UI_BP_CreatureCallout";
/// A standing player's plate height above its avatar origin (m); seated or mounted it keeps the
/// same gap above the head (`net::avatar::tag_lift`).
pub const PLATE_LIFT: f32 = 1.15;
/// The lock-on reticle's sparkle material (`MM_UI_GlitterRise`).
const GLITTER_RETICLE: &str = "/Game/UI/FX/MI_UI_GlitterReticle";

/// HL's attack indicators (the "spidey sense" over an attacker): blockable / unblockable.
pub const ATTACK_IND: &str = "/Game/VFX/Niagara/MechanicsFX/AttackIndicatorFX/VFX_NS_AttackInd_Enemy";
pub const ATTACK_IND_UNBLOCK: &str = "/Game/VFX/Niagara/MechanicsFX/AttackIndicatorFX/VFX_NS_AttackInd_Enemy_Unblock";
/// Niagara systems this module plays (loaded with the spell library, `spellvfx::EXTRA_SYSTEMS`).
pub const FX_SYSTEMS: &[&str] = &[ATTACK_IND, ATTACK_IND_UNBLOCK];

/// Named bosses (the server's boss kinds, docs/design/enemies.md §7): HL gives them the boss
/// meter, not the overhead callout.
pub fn is_boss(kind: &str) -> bool {
    matches!(kind, "tombprotector_boss" | "goblin_ranrok" | "rookwood")
}

/// `UI_CA_EnemyHealthBar`'s rows (`LUT Selector`): 0 red, 1 orange-yellow, 2 green, 3 cyan,
/// 4 purple, 5 white. A raised coloured shield (`shared::combat::SHIELD_*`, HL's shield colours)
/// shows in its colour; no shield = HL's red.
pub fn shield_lut_row(shield: u8) -> f32 {
    match shield {
        shared::combat::SHIELD_A => 1.0,
        shared::combat::SHIELD_B => 4.0,
        shared::combat::SHIELD_BOSS => 5.0,
        _ => 0.0,
    }
}

/// Enemy UI visibility rule (HL draws an enemy's UI once it is in a fight, or hurt; never
/// once defeated).
pub fn callout_shown(in_combat: bool, hurt: bool, defeated: bool) -> bool {
    !defeated && (in_combat || hurt)
}

/// HL's trailing damage "ghost": holds for a moment after a hit, then drains to the fill.
pub fn ghost_step(ghost: f32, progress: f32, since_hit: f32, dt: f32) -> f32 {
    if progress >= ghost {
        progress
    } else if since_hit < GHOST_HOLD_S {
        ghost
    } else {
        (ghost - GHOST_DRAIN_PER_S * dt).max(progress)
    }
}
const GHOST_HOLD_S: f32 = 0.6;
/// HL's Protego perfect-block window (`BP_ProtegoSpell` `LevelDataArray.PerfectTime`).
const PERFECT_TIME_S: f32 = 0.1;
/// Time from a creature starting an attack to its hit, for the indicator (our melee windup).
const MELEE_WINDUP_S: f32 = 0.8;
const GHOST_DRAIN_PER_S: f32 = 0.6;

/// An enemy callout's live state (on the avatar).
#[derive(Component)]
struct Callout {
    data: Entity,
    bar: Option<Handle<HlHealthBarMaterial>>,
    shown: bool,
    ghost: f32,
    last_hp: f32,
    since_hit: f32,
    /// Seconds left of the defeat outro before the widget hides.
    outro: f32,
}

/// A player's name plate (on the avatar).
#[derive(Component)]
struct Plate {
    bound: bool,
    /// The nameplate drawn (social pass): redrawn when it changes.
    drawn: Option<Nameplate>,
}

/// A floating damage number (its own entity, despawned after HL's animation).
#[derive(Component)]
struct DamagePopup {
    left: f32,
    started: bool,
}

/// The lock-on reticle's anchor entity.
#[derive(Component)]
struct LockAnchor {
    hard: Option<bool>,
    /// HL's glitter (`MI_UI_GlitterReticle`) is live on the rings.
    glitter: bool,
}

#[derive(Resource, Default)]
struct Reticle {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    built_scale: f32,
    shown: Option<bool>,
}

pub fn register(app: &mut App) {
    app.init_resource::<TopMeters>().init_resource::<Reticle>().add_systems(
        Update,
        (
            (attach_widgets, drive_callouts, bind_plates).chain(),
            top_meters,
            damage_numbers,
            reticle,
            lock_reticle,
            telegraphs,
        )
            .in_set(crate::net::NetSet),
    );
}

fn window_scale(ui: &HlUi, win: &Query<&Window, With<PrimaryWindow>>) -> (f32, f32) {
    match win.single() {
        Ok(w) => (ui.dpi_scale(crate::shot::view_size(w), w.scale_factor()), w.scale_factor()),
        Err(_) => (1.0, 1.0),
    }
}

/// HL's display name for an enemy definition (`DW_Poacher_Grunt` → "Poacher Tracker"), unless the server named
/// this body itself (rc102: a world boss wears its Infamous Foe's name over a generic body).
fn enemy_name(ui: &HlUi, c: &Creature, sent: &str) -> String {
    if !sent.is_empty() && sent != shared::enemy::default_name(&c.def) {
        return sent.to_owned();
    }
    ui.loc(&c.def).map(str::to_owned).unwrap_or_else(|| sent.to_owned())
}

/// New avatars: hostile non-boss creatures get HL's enemy callout, players HL's name plate.
fn attach_widgets(
    mut commands: Commands,
    ui: Res<HlUi>,
    art: Option<Res<crate::net::creatures::CreatureArt>>,
    new: Query<(Entity, &RemoteAvatar), Added<RemoteAvatar>>,
    data: Query<(&PlayerName, Option<&Creature>, Option<&Vitals>, Has<Npc>)>,
) {
    for (av, a) in &new {
        let Ok((name, creature, vitals, npc)) = data.get(a.data) else { continue };
        match creature {
            Some(c) if c.hostile && !is_boss(&c.kind) => {
                let above = art.as_ref().map_or(2.0, |t| t.bar_above_body(&c.kind));
                let mut w = HlWorldWidget::new(CALLOUT, Vec3::Y * above).text("TargetName_Label", enemy_name(&ui, c, &name.0)).text("LevelText", c.level.max(1).to_string());
                w.max_m = 45.0;
                w.scale = 0.9;
                w.hidden = true;
                let hp = vitals.map_or(c.max_hp, |v| v.hp);
                commands.entity(av).try_insert((w, Callout { data: a.data, bar: None, shown: false, ghost: 1.0, last_hp: hp, since_hit: 10.0, outro: 0.0 }));
            }
            None if !npc => {
                let mut w = HlWorldWidget::new(PLATE, Vec3::Y * PLATE_LIFT).text("TargetName_Label", name.0.clone());
                w.max_m = 40.0;
                w.scale = 0.75;
                commands.entity(av).try_insert((w, Plate { bound: false, drawn: None }));
            }
            _ => {}
        }
    }
}

fn drive_callouts(
    mut commands: Commands,
    time: Res<Time>,
    render_tick: Option<Res<RenderTick>>,
    look: Res<HealthBarLook>,
    mut mats: ResMut<Assets<HlHealthBarMaterial>>,
    data: Query<(&Vitals, &CombatState, &Creature, &CreatureState)>,
    mut q: Query<(&mut Callout, &mut HlWorldWidget, Option<&Anchored>)>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let dt = time.delta_secs();
    let tick = render_tick.map_or(0, |r| r.0.max(0.0) as u32);
    for (mut c, mut w, anchored) in &mut q {
        let Ok((v, st, cr, cs)) = data.get(c.data) else { continue };
        let max = cr.max_hp.max(1.0);
        let progress = (v.hp / max).clamp(0.0, 1.0);
        if v.hp < c.last_hp - 0.01 {
            c.since_hit = 0.0;
        } else {
            c.since_hit += dt;
        }
        c.last_hp = v.hp;
        c.ghost = ghost_step(c.ghost, progress, c.since_hit, dt);
        let defeated = st.knocked_out(tick) || cs.phase == Phase::Defeated;
        let want = callout_shown(cs.in_combat(), v.hp < cr.max_hp - 0.5, defeated);
        let Some(a) = anchored else {
            w.hidden = !want;
            continue;
        };
        if c.bar.is_none()
            && let Some(bar) = a.inst.get("FancyHealthBar/TheBar")
        {
            c.bar = bind_health_bar(&mut commands, &look, &mut mats, bar);
        }
        // HL recolours the bar through its curve atlas row (`LUT Selector`) for a raised
        // coloured shield: the enemies module's shield type picks the row.
        let row = shield_lut_row(if st.protego { st.shield } else { 0 }) * 0.125 + 0.0675;
        if let Some(h) = c.bar.as_ref()
            && mats.get(h).is_some_and(|m| (m.params.state.x - progress).abs() > 1e-4 || (m.params.state.y - c.ghost).abs() > 1e-4 || (m.params.state.w - row).abs() > 1e-4)
            && let Some(mut m) = mats.get_mut(h)
        {
            m.set(progress, c.ghost);
            m.params.state.w = row;
        }
        // Show / defeat transitions with HL's own animations.
        if want && !c.shown {
            c.shown = true;
            c.outro = 0.0;
            w.hidden = false;
            if let Ok(mut pl) = players.get_mut(a.holder) {
                pl.play(&a.inst, "Intro", false);
            }
        } else if !want && c.shown {
            c.shown = false;
            if defeated && c.outro <= 0.0 {
                c.outro = 1.25;
                if let Ok(mut pl) = players.get_mut(a.holder) {
                    pl.play(&a.inst, "Outro_Erode", false);
                }
            } else {
                w.hidden = true;
            }
        }
        if c.outro > 0.0 {
            c.outro -= dt;
            if c.outro <= 0.0 {
                w.hidden = true;
            }
        }
    }
}

/// Player plates: HL's name border of the creature callout, with the player's [`Nameplate`].
fn bind_plates(mut commands: Commands, mut ui: ResMut<HlUi>, mut q: Query<(&mut Plate, &Anchored, &RemoteAvatar)>, data: Query<(&PlayerName, Option<&Nameplate>)>) {
    let on = nameplates_on();
    for (mut p, a, av) in &mut q {
        if !p.bound {
            for hide in ["CreaturePanel", "HealthBorder", "npcStatusBorder", "Border_GenderColor", "Border_AlbinoColour"] {
                if let Some(e) = a.inst.get(hide) {
                    set_shown(&mut commands, e, false);
                }
            }
            p.bound = true;
        }
        let Ok((name, Some(plate))) = data.get(av.data) else { continue };
        if !on || p.drawn.as_ref() == Some(plate) {
            continue;
        }
        if apply_plate(&mut commands, &mut ui, &a.inst, &name.0, plate) {
            p.drawn = Some(plate.clone());
        }
    }
}

/// `OPENHL_NAMEPLATES=0`: plates show the plain name.
fn nameplates_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_NAMEPLATES"))
}

/// The name in its house colour (on HL's callout plate).
pub fn house_tint(house: Option<House>) -> Color {
    match house {
        Some(House::Gryffindor) => Color::srgb(0.88, 0.36, 0.28),
        Some(House::Hufflepuff) => Color::srgb(0.96, 0.80, 0.32),
        Some(House::Ravenclaw) => Color::srgb(0.48, 0.64, 0.96),
        Some(House::Slytherin) => Color::srgb(0.38, 0.78, 0.50),
        None => Color::srgb(0.85, 0.85, 0.85),
    }
}

/// HL's house crest (`/Game/UI/Icons/Misc/UI_T_<House>_Large`, the house selection art).
pub fn crest(house: House) -> String {
    let n = match house {
        House::Gryffindor => "Gryffindor",
        House::Hufflepuff => "Hufflepuff",
        House::Ravenclaw => "Ravenclaw",
        House::Slytherin => "Slytherin",
    };
    format!("/Game/UI/Icons/Misc/UI_T_{n}_Large")
}

/// "Ada" or "Ada, Mentor".
pub fn plate_text(name: &str, plate: &Nameplate) -> String {
    if plate.title.is_empty() { name.to_owned() } else { format!("{name}, {}", plate.title) }
}

/// Draws `plate` on a bound `UI_BP_CreatureCallout` instance; `false` while the crest is loading.
pub fn apply_plate(commands: &mut Commands, ui: &mut HlUi, inst: &super::build::HlInstance, name: &str, plate: &Nameplate) -> bool {
    if let Some(e) = inst.get("TargetName_Label") {
        set_text(commands, e, plate_text(name, plate));
        set_tint(commands, e, house_tint(plate.house));
    }
    let mut ready = true;
    if let (Some(border), Some(icon)) = (inst.get("Border_GenderColor"), inst.get("Creature_GenderIcon")) {
        match plate.house.map(crest) {
            Some(path) => {
                ui.request_images([path.as_str()]);
                match ui.image(&path) {
                    Some((img, _)) => {
                        super::build::set_image(commands, icon, img);
                        set_shown(commands, border, true);
                    }
                    None => ready = false,
                }
            }
            None => set_shown(commands, border, false),
        }
    }
    // A Dark player: HL's enemy level triangle with their Combat Level.
    if let Some(e) = inst.get("npcStatusBorder") {
        set_shown(commands, e, plate.dark);
    }
    if plate.dark
        && let Some(e) = inst.get("LevelText")
    {
        set_text(commands, e, plate.cl.max(1).to_string());
    }
    ready
}

/// A progress bar widget's fill (0..=1).
fn set_progress(commands: &mut Commands, bar: Entity, children: &Query<&Children>, fills: &Query<&Node, With<HlProgressFill>>, pct: f32) {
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

/// A top-of-screen HL meter (boss / locked target): its widget, built at the window's scale.
#[derive(Default)]
struct Meter {
    root: Option<Entity>,
    holder: Option<Entity>,
    inst: Option<HlInstance>,
    built_scale: f32,
    /// The enemy shown (its replicated data entity).
    shown: Option<Entity>,
    ghost: f32,
    since_hit: f32,
    last_hp: f32,
}

impl Meter {
    /// Spawns (or rebuilds at a new scale) the meter widget `name`; false until it is up.
    fn ensure(&mut self, commands: &mut Commands, ui: &mut HlUi, theme: &UiTheme, win: &Query<&Window, With<PrimaryWindow>>, name: &str, z: i32) -> bool {
        ui.request(name);
        let (scale, phys) = window_scale(ui, win);
        if self.inst.is_some() && (scale - self.built_scale).abs() > 0.01 {
            if let Some(r) = self.root.take() {
                commands.entity(r).despawn();
            }
            self.inst = None;
            self.shown = None;
        }
        if self.inst.is_none() {
            if !theme.settled() || ui.ready(name).is_none() {
                return false;
            }
            let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(z), Name::new(format!("HL {name}")))).id();
            let Some((holder, inst)) = spawn_widget(commands, ui, theme, name, Some(root), None, scale, phys) else { return false };
            self.root = Some(root);
            self.holder = Some(holder);
            self.inst = Some(inst);
            self.built_scale = scale;
        }
        true
    }
}

#[derive(Resource, Default)]
struct TopMeters {
    boss: Meter,
    target: Meter,
}

/// One frame of a top meter: shows `target` (data entity, HL name, level, hp fraction) in the
/// widget's `border`, or hides it; `anim` is HL's show animation, `ghost_bar` HL's trailing
/// damage bar when the widget has one.
#[allow(clippy::too_many_arguments)]
fn drive_meter(commands: &mut Commands, m: &mut Meter, target: Option<(Entity, String, u8, f32)>, border: &str, anim: &str, ghost_bar: Option<&str>, dt: f32, children: &Query<&Children>, fills: &Query<&Node, With<HlProgressFill>>, players: &mut Query<&mut HlAnimPlayer>) {
    let Some(inst) = m.inst.clone() else { return };
    let b = inst.get(border);
    match target {
        Some((e, name, level, frac)) => {
            if m.shown != Some(e) {
                m.shown = Some(e);
                m.ghost = frac;
                m.last_hp = frac;
                if let Some(b) = b {
                    set_shown(commands, b, true);
                }
                if let Some(t) = inst.get("TargetName") {
                    set_text(commands, t, name);
                }
                if let Some(l) = inst.get("Level") {
                    set_text(commands, l, level.max(1).to_string());
                }
                for hide in ["CreatureGender", "Albino", "Poofs"] {
                    if let Some(h) = inst.get(hide) {
                        set_shown(commands, h, false);
                    }
                }
                if let Some(mut pl) = m.holder.and_then(|h| players.get_mut(h).ok()) {
                    pl.play(&inst, anim, false);
                }
            }
            if frac < m.last_hp - 1e-4 {
                m.since_hit = 0.0;
            } else {
                m.since_hit += dt;
            }
            m.last_hp = frac;
            m.ghost = ghost_step(m.ghost, frac, m.since_hit, dt);
            if let Some(bar) = inst.get("targetHealthBar") {
                set_progress(commands, bar, children, fills, frac);
            }
            if let Some(bar) = ghost_bar.and_then(|g| inst.get(g)) {
                set_progress(commands, bar, children, fills, m.ghost);
            }
        }
        None => {
            if m.shown.take().is_some()
                && let Some(b) = b
            {
                set_shown(commands, b, false);
            }
        }
    }
}

/// HL's top meters: the boss meter for the nearest engaged named boss, else HL's locked-target
/// meter (`UI_BP_NPCHealthMeter`) for an enemy `net::lockon::LockOn` holds (never a player).
fn top_meters(
    mut commands: Commands,
    mut meters: ResMut<TopMeters>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    time: Res<Time>,
    real: Res<Time<Real>>,
    render_tick: Option<Res<RenderTick>>,
    lock: Option<Res<crate::net::lockon::LockOn>>,
    win: Query<&Window, With<PrimaryWindow>>,
    me: Query<&GlobalTransform, With<crate::camera::LocalPlayer>>,
    enemies: Query<(Entity, &crate::net::RemoteView, &PlayerName, &Vitals, &CombatState, &Creature, &CreatureState)>,
    children: Query<&Children>,
    fills: Query<&Node, With<HlProgressFill>>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let Ok(me) = me.single() else { return };
    let tick = render_tick.map_or(0, |r| r.0.max(0.0) as u32);
    let dt = time.delta_secs();
    let alive = |st: &CombatState, cs: &CreatureState| !st.knocked_out(tick) && cs.phase != Phase::Defeated;
    let info = |e: Entity, name: &PlayerName, v: &Vitals, c: &Creature| (e, enemy_name(&ui, c, &name.0), c.level, (v.hp / c.max_hp.max(1.0)).clamp(0.0, 1.0));
    let boss = enemies
        .iter()
        .filter(|(_, v, _, _, st, c, cs)| is_boss(&c.kind) && c.hostile && cs.in_combat() && alive(st, cs) && v.pos.distance(me.translation()) < 60.0)
        .min_by(|a, b| a.1.pos.distance(me.translation()).total_cmp(&b.1.pos.distance(me.translation())))
        .map(|(e, _, n, v, _, c, _)| info(e, n, v, c));
    let locked = lock
        .filter(|l| l.active(real.elapsed_secs()) && !l.is_player)
        .and_then(|l| l.target)
        .and_then(|t| enemies.get(t).ok())
        .filter(|(_, _, _, _, st, c, cs)| c.hostile && !is_boss(&c.kind) && alive(st, cs))
        .map(|(e, _, n, v, _, c, _)| info(e, n, v, c))
        .filter(|_| boss.is_none());
    let m = &mut *meters;
    if (boss.is_some() || m.boss.inst.is_some()) && m.boss.ensure(&mut commands, &mut ui, &theme, &win, BOSS, 6) {
        drive_meter(&mut commands, &mut m.boss, boss, "bossHealthBorder", "ShowBossHealthMeter", None, dt, &children, &fills, &mut players);
    }
    if (locked.is_some() || m.target.inst.is_some()) && m.target.ensure(&mut commands, &mut ui, &theme, &win, TARGET, 6) {
        drive_meter(&mut commands, &mut m.target, locked, "TargetCallout", "FadeIn", Some("DamageBar"), dt, &children, &fills, &mut players);
    }
}

/// HL's damage numbers over enemies — and, PvP being open (owner, 2026-10-05), other players —
/// that lose health.
fn damage_numbers(
    mut commands: Commands,
    time: Res<Time>,
    mut ui: ResMut<HlUi>,
    art: Option<Res<crate::net::creatures::CreatureArt>>,
    avatars: Query<(&GlobalTransform, &RemoteAvatar)>,
    enemies: Query<(Entity, &Vitals, Option<&Creature>, Has<Npc>)>,
    mut last: Local<HashMap<Entity, f32>>,
    mut popups: Query<(Entity, &mut DamagePopup, Option<&Anchored>)>,
    mut players: Query<&mut HlAnimPlayer>,
) {
    let dt = time.delta_secs();
    for (e, mut p, a) in &mut popups {
        if let (false, Some(a)) = (p.started, a) {
            p.started = true;
            if let Some(r) = a.inst.get("NumberRays") {
                set_shown(&mut commands, r, false);
            }
            if let Some(s) = a.inst.get("Number_Stun") {
                set_shown(&mut commands, s, false);
            }
            if let Ok(mut pl) = players.get_mut(a.holder) {
                pl.play(&a.inst, "Damage", false);
            }
        }
        p.left -= dt;
        if p.left <= 0.0 {
            commands.entity(e).despawn();
        }
    }
    if ui.ready(DAMAGE).is_none() {
        // Numbers start once HL's widget is decoded.
        if !enemies.is_empty() {
            ui.request(DAMAGE);
        }
        return;
    }
    let mut seen = Vec::with_capacity(last.len());
    for (data, v, c, npc) in &enemies {
        // Hostile creatures and players (not ambient NPCs or passive wildlife). The local player
        // has no `RemoteAvatar`, so its own losses never pop up here.
        if c.is_some_and(|c| !c.hostile) || (c.is_none() && npc) {
            continue;
        }
        seen.push(data);
        let prev = last.insert(data, v.hp).unwrap_or(v.hp);
        let dmg = prev - v.hp;
        if dmg < 0.5 {
            continue;
        }
        let Some((gt, _)) = avatars.iter().find(|(_, a)| a.data == data) else { continue };
        let above = c.and_then(|c| art.as_ref().map(|t| t.bar_above_body(&c.kind))).unwrap_or(2.0);
        // A little scatter so quick hits don't stack exactly.
        let k = (time.elapsed_secs() * 7.31 + (data.to_bits() % 997) as f32 * 0.618).fract();
        let jitter = Vec3::new(k - 0.5, 0.0, (k * 3.7).fract() - 0.5) * 0.4;
        let mut w = HlWorldWidget::new(DAMAGE, Vec3::ZERO).text("Number", format!("{}", dmg.round() as i32));
        w.max_m = 45.0;
        w.scale = 0.8;
        w.pivot = Vec2::new(0.5, 0.5);
        commands.spawn((Name::new("HL damage number"), Transform::from_translation(gt.translation() + Vec3::Y * (above + 0.35) + jitter), GlobalTransform::default(), w, DamagePopup { left: 2.5, started: false }));
    }
    last.retain(|k, _| seen.contains(k));
}

fn reticle(
    mut commands: Commands,
    mut ret: ResMut<Reticle>,
    mut ui: ResMut<HlUi>,
    theme: Res<UiTheme>,
    win: Query<&Window, With<PrimaryWindow>>,
    me: Query<(), With<crate::camera::LocalPlayer>>,
    cursor: Query<&bevy::window::CursorOptions, With<PrimaryWindow>>,
) {
    if me.is_empty() {
        return;
    }
    ui.request(RETICLE);
    let (scale, phys) = window_scale(&ui, &win);
    if ret.inst.is_some() && (scale - ret.built_scale).abs() > 0.01 {
        if let Some(r) = ret.root.take() {
            commands.entity(r).despawn();
        }
        ret.inst = None;
        ret.shown = None;
    }
    if ret.inst.is_none() {
        if !theme.settled() || ui.ready(RETICLE).is_none() {
            return;
        }
        let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(4), Name::new("HL reticle"))).id();
        let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, RETICLE, Some(root), None, scale, phys) else { return };
        ret.root = Some(root);
        ret.inst = Some(inst);
        ret.built_scale = scale;
    }
    let aiming = cursor.single().is_ok_and(|c| c.grab_mode != bevy::window::CursorGrabMode::None);
    if ret.shown != Some(aiming)
        && let Some(p) = ret.inst.as_ref().and_then(|i| i.get("Primary"))
    {
        set_shown(&mut commands, p, aiming);
        ret.shown = Some(aiming);
    }
}

#[allow(clippy::too_many_arguments)]
fn lock_reticle(
    mut commands: Commands,
    time: Res<Time<Real>>,
    lock: Option<Res<crate::net::lockon::LockOn>>,
    mut q: Query<(Entity, &mut Transform, &mut HlWorldWidget, &mut LockAnchor, Option<&Anchored>)>,
    mut ui: ResMut<HlUi>,
    mut looks: ResMut<super::uimat::GlitterLooks>,
    mut gmats: ResMut<Assets<super::uimat::HlGlitterMaterial>>,
) {
    let Some(lock) = lock else { return };
    let active = lock.active(time.elapsed_secs());
    let point = lock.point.filter(|_| active);
    let Ok((_, mut tf, mut w, mut anchor, anchored)) = q.single_mut() else {
        if point.is_some() {
            let mut w = HlWorldWidget::new(LOCK, Vec3::ZERO);
            w.max_m = crate::net::lockon::LOCK_RANGE + 5.0;
            w.scale = 0.8;
            w.pivot = Vec2::new(0.5, 0.5);
            commands.spawn((Name::new("HL lock-on reticle"), Transform::default(), GlobalTransform::default(), w, LockAnchor { hard: None, glitter: false }));
        }
        return;
    };
    match point {
        Some(p) => {
            tf.translation = p;
            w.hidden = false;
        }
        None => w.hidden = true,
    }
    let Some(a) = anchored else { return };
    // HL's sparkle overlay: its animated glitter material, live.
    if !anchor.glitter
        && let Some(s) = a.inst.get("Sparkles")
        && super::uimat::bind_glitter(&mut commands, &mut ui, &mut looks, &mut gmats, s, GLITTER_RETICLE).is_some()
    {
        anchor.glitter = true;
    }
    if anchor.hard != Some(lock.hard) {
        anchor.hard = Some(lock.hard);
        if let Some(d) = a.inst.get("RedDot") {
            set_shown(&mut commands, d, lock.hard);
            set_tint(&mut commands, d, Color::WHITE);
        }
    }
}

/// HL's attack indicator over an enemy starting an attack and over every incoming bolt's caster.
fn telegraphs(
    mut commands: Commands,
    time: Res<Time<Real>>,
    lib: Option<Res<crate::spellvfx::Library>>,
    art: Option<Res<crate::net::creatures::CreatureArt>>,
    threats: Option<Res<crate::net::lockon::Threats>>,
    creatures: Query<(Entity, &Creature, &CreatureState)>,
    ids: Query<(Entity, &PlayerId)>,
    avatars: Query<(&GlobalTransform, &RemoteAvatar)>,
    mut seen_seq: Local<HashMap<Entity, u8>>,
    mut cooldown: Local<HashMap<Entity, f32>>,
) {
    // HL's indicator (`VFX_NE_Directional_Ray`, a 0.7 x 3 m camera-facing sprite) drew as tall
    // flat yellow columns in enemies-7: its material `VFX_PM_Ray_2Sided` is texture-less and fell
    // to the plain sprite family. spellvfx now draws the master's `VFX_MF_RayMaskForQuad` glint
    // (flag::RAY). On by default; `OPENHL_ATTACK_IND=0` hides it.
    if std::env::var("OPENHL_ATTACK_IND").is_ok_and(|v| v == "0") {
        return;
    }
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let now = time.elapsed_secs();
    let head = |data: Entity, kind: Option<&str>| -> Option<Vec3> {
        let (gt, _) = avatars.iter().find(|(_, a)| a.data == data)?;
        let above = kind.map_or(2.1, |k| art.as_ref().map_or(2.0, |t| t.bar_above_body(k)) + 0.45);
        Some(gt.translation() + Vec3::Y * above)
    };
    // HL's indicator takes the time to impact (`User.EstimatedTime`, s) and the perfect-block
    // window (`User.PerfectTiming`; HL's Protego `PerfectTime` is 0.1 s).
    let mut fire = |commands: &mut Commands, data: Entity, pos: Vec3, unblockable: bool, eta: f32| {
        if cooldown.get(&data).is_some_and(|t| now < *t) {
            return;
        }
        cooldown.insert(data, now + 0.9);
        let path = if unblockable { ATTACK_IND_UNBLOCK } else { ATTACK_IND };
        info!("telegraph: {} at ({:.1}, {:.1}, {:.1}) eta {eta:.2} s", if unblockable { "unblockable" } else { "blockable" }, pos.x, pos.y, pos.z);
        let played = crate::spellvfx::play_system_with(commands, &lib, path, pos, Vec3::Y, None, 1.0, &[("User.EstimatedTime", &[eta.max(0.1)]), ("User.PerfectTiming", &[PERFECT_TIME_S])], &[]);
        if played.effects.is_empty() {
            warn!("telegraph: {path} did not spawn (system not loaded)");
        }
    };
    for (data, c, cs) in &creatures {
        if !c.hostile {
            continue;
        }
        let prev = seen_seq.insert(data, cs.action_seq);
        // Protocol 0024: the server says how long until the blow / spell lands and whether it is
        // HL's red (unblockable) kind; an action without a lead (a taunt) gets no indicator.
        // `OPENHL_ATTACK_IND_LEGACY=1`: every Engage action, blockable, 0.8 s (the old guess).
        let legacy = std::env::var("OPENHL_ATTACK_IND_LEGACY").is_ok_and(|v| v == "1");
        let (eta, red) = if legacy { (Some(MELEE_WINDUP_S), false) } else { (cs.windup_secs(), cs.flags & CS_UNBLOCKABLE != 0) };
        if prev.is_some_and(|p| p != cs.action_seq)
            && cs.phase == Phase::Engage
            && let Some(eta) = eta
            && let Some(p) = head(data, Some(&c.kind))
        {
            fire(&mut commands, data, p, red, eta);
        }
    }
    if let Some(t) = threats {
        for th in &t.0 {
            let Some((data, _)) = ids.iter().find(|(_, id)| id.0 == th.caster) else { continue };
            let kind = creatures.get(data).ok().map(|(_, c, _)| c.kind.as_str());
            if let Some(p) = head(data, kind) {
                fire(&mut commands, data, p, th.unblockable, th.eta);
            }
        }
    }
    cooldown.retain(|_, t| *t > now - 5.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bosses_get_the_meter_not_the_callout() {
        assert!(is_boss("rookwood"));
        assert!(is_boss("goblin_ranrok"));
        assert!(is_boss("tombprotector_boss"));
        assert!(!is_boss("troll"));
        assert!(!is_boss("tombprotector_grunt"));
    }

    #[test]
    fn shield_rows_follow_hl_colours() {
        assert_eq!(shield_lut_row(0), 0.0);
        assert_eq!(shield_lut_row(shared::combat::SHIELD_A), 1.0);
        assert_eq!(shield_lut_row(shared::combat::SHIELD_B), 4.0);
        assert_eq!(shield_lut_row(shared::combat::SHIELD_C), 0.0);
        assert_eq!(shield_lut_row(shared::combat::SHIELD_BOSS), 5.0);
    }

    /// rc102: an ordinary body shows HL's name of its class; a world boss (named by the server) shows its own.
    #[test]
    fn callout_names_a_named_foe() {
        let mut d = hlassets::decode::loc::LocDict::default();
        d.map.insert("DW_Poacher_Captain".into(), "Poacher Duellist".into());
        let ui = HlUi { loc: Some(std::sync::Arc::new(d)), ..default() };
        let c = Creature { kind: "darkwizard".into(), def: "DW_Poacher_Captain".into(), variant: 0, hostile: true, level: 18, max_hp: 900.0 };
        assert_eq!(enemy_name(&ui, &c, "Poacher Captain"), "Poacher Duellist", "the server's default: HL's own name");
        assert_eq!(enemy_name(&ui, &c, "Ailsa Travers"), "Ailsa Travers", "a world boss");
        assert_eq!(enemy_name(&ui, &c, ""), "Poacher Duellist");
        let bare = Creature { def: "DW_Unknown_Thing".into(), ..c };
        assert_eq!(enemy_name(&ui, &bare, "Unknown Thing"), "Unknown Thing", "no loc: the sent name");
    }

    #[test]
    fn callout_rule() {
        assert!(callout_shown(true, false, false));
        assert!(callout_shown(false, true, false));
        assert!(!callout_shown(false, false, false));
        assert!(!callout_shown(true, true, true));
    }

    #[test]
    fn ghost_holds_then_drains_to_fill() {
        // A hit just landed: the ghost holds where it was.
        assert_eq!(ghost_step(0.8, 0.5, 0.1, 0.016), 0.8);
        // After the hold it drains, never below the fill.
        let g = ghost_step(0.8, 0.5, 1.0, 0.1);
        assert!(g < 0.8 && g > 0.5);
        assert_eq!(ghost_step(0.51, 0.5, 1.0, 1.0), 0.5);
        // Healing pulls the ghost up with the fill.
        assert_eq!(ghost_step(0.4, 0.7, 0.0, 0.016), 0.7);
    }
}
