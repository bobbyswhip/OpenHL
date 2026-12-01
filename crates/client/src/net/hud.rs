//! M6 combat HUD (windowed): health and mana bars, the spell bar with
//! cooldowns, a crosshair, the knocked-out banner, refused-cast notes, and (M4b) HL's
//! enemy health bars over enemies. Players and NPCs get no bar (no boss bars, no
//! lock-on: players are players).

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use bevy::prelude::*;
use lightyear::prelude::*;
use shared::combat::*;

use super::{
    RenderTick,
    avatar::RemoteAvatar,
    combat::{CombatClient, cooldown_left},
    spellfx::spell_color,
};
use crate::camera::{LocalPlayer, OrbitCam};

pub struct CombatHudPlugin;

impl Plugin for CombatHudPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, (update_bars, show_mana_bar, update_spell_bar, update_banner, spawn_overhead, cleanup_overhead, theme_hud).in_set(super::NetSet))
            .add_systems(PostUpdate, place_overhead.after(bevy::transform::TransformSystems::Propagate).in_set(super::NetSet));
        // The launcher's app arms the client later (`net::arm`): the HUD appears then.
        if app.world().contains_resource::<super::NetDeferred>() {
            app.add_systems(Update, spawn_hud.run_if(resource_added::<super::NetSettings>).before(super::NetSet));
        } else {
            app.add_systems(Startup, spawn_hud);
        }
    }
}

#[derive(Component)]
struct HpFill;
#[derive(Component)]
struct ManaFill;
#[derive(Component)]
struct AncientFill;
/// The mana bar's frame: shown only while spells cost mana (spell feel G2: HL has no mana,
/// `shared::combat::MANA_COSTS`).
#[derive(Component)]
struct ManaBar;
#[derive(Component)]
struct HpText;
#[derive(Component)]
struct SlotCooldown(Spell);
#[derive(Component)]
struct SlotFrame(Spell);
#[derive(Component)]
struct Banner;
#[derive(Component)]
struct Crosshair;
/// The hand-built health text and bar, Ancient Magic bar and spell rows: hidden once HL's own HUD
/// (`crate::hlui::hud`) is up (its health bar replaces them, and it hides under HL's menus); mana stays.
#[derive(Component)]
pub struct LegacyHudVitals;

/// The M6 duel set (LMB + 1–9).
const ROW1: [(Spell, &str); 10] = [
    (Spell::BasicCast, "LMB"),
    (Spell::Stupefy, "1"),
    (Spell::Expelliarmus, "2"),
    (Spell::Levioso, "3"),
    (Spell::Accio, "4"),
    (Spell::Depulso, "5"),
    (Spell::Incendio, "6"),
    (Spell::Confringo, "7"),
    (Spell::ArrestoMomentum, "8"),
    (Spell::Glacius, "9"),
];
/// Roadmap item 7's rest of the second wave (Shift+1–6).
const ROW2: [(Spell, &str); 6] = [
    (Spell::Descendo, "S1"),
    (Spell::Diffindo, "S2"),
    (Spell::Bombarda, "S3"),
    (Spell::Flipendo, "S4"),
    (Spell::Petrificus, "S5"),
    (Spell::Disillusionment, "S6"),
];
/// The Ancient Magic finisher (meter-gated, not mana-gated — see [`update_spell_bar`]).
const FINISHER: (Spell, &str) = (Spell::AncientFinisher, "R");

/// The slots a player may see: Ancient Magic is cut from the release (owner 2026-10-06), so
/// [`shared::combat::player_castable`] drops the R finisher slot rather than advertise it. The
/// slot's code stays; it comes back by itself if `player_castable` admits the spell again.
fn shown_slots(slots: &[(Spell, &'static str)]) -> Vec<(Spell, &'static str)> {
    slots.iter().copied().filter(|s| player_castable(s.0)).collect()
}

/// Whether the hand-built Ancient Magic bar is shown (hidden while Ancient Magic is cut; it is
/// still built, since [`update_bars`] binds to it).
fn ancient_bar_shown() -> bool {
    player_castable(Spell::AncientFinisher)
}

/// HL's look for the vitals and spell slots once `crate::ui_theme` has read it: the meter's
/// tileable fill (`UI_BP_PSO_FS`'s fill brush) under the bar colours, HL's menu-button plate
/// behind each slot. Fonts come from the theme's default-font pass.
fn theme_hud(
    mut commands: Commands,
    theme: Option<Res<crate::ui_theme::UiTheme>>,
    fills: Query<(Entity, &BackgroundColor), (Or<(With<HpFill>, With<ManaFill>, With<AncientFill>)>, Without<ImageNode>)>,
    slots: Query<Entity, (With<SlotFrame>, Without<ImageNode>)>,
) {
    let Some(t) = theme.filter(|t| t.ready) else { return };
    if let Some(img) = t.image("bar_fill") {
        for (e, bg) in &fills {
            commands.entity(e).insert((
                ImageNode { color: bg.0, image_mode: NodeImageMode::Tiled { tile_x: true, tile_y: false, stretch_value: 1.0 }, ..ImageNode::new(img.clone()) },
                BackgroundColor(Color::NONE),
            ));
        }
    }
    if let Some(img) = t.image("button_back") {
        for e in &slots {
            commands.entity(e).insert(ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(img.clone()) });
        }
    }
}

fn bar(parent: &mut ChildSpawnerCommands, color: Color, marker: impl Bundle, outer: impl Bundle, shown: bool) {
    let display = if shown { Display::Flex } else { Display::None };
    parent
        .spawn((
            outer,
            Node { display, width: px(260), height: px(12), margin: UiRect::vertical(px(2)), border: UiRect::all(px(1)), ..default() },
            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.55)),
            BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.25)),
        ))
        .with_children(|b| {
            b.spawn((Node { width: percent(100), height: percent(100), ..default() }, BackgroundColor(color), marker));
        });
}

fn spawn_hud(mut commands: Commands, existing: Query<(), With<HpFill>>) {
    // Once per process: a second online session (the launcher's Exit to Main Menu, then Play)
    // re-arms the client, and a second HUD would break every `Single` below.
    if !existing.is_empty() {
        return;
    }
    // Bottom centre: vitals over the spell bar.
    commands
        .spawn(Node {
            position_type: PositionType::Absolute,
            bottom: px(34),
            left: px(0),
            right: px(0),
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            ..default()
        })
        .with_children(|col| {
            col.spawn((Text::new(""), TextFont { font_size: 13.0.into(), ..default() }, TextColor(Color::WHITE), HpText, LegacyHudVitals));
            bar(col, Color::srgb(0.8, 0.12, 0.1), HpFill, LegacyHudVitals, true);
            bar(col, Color::srgb(0.2, 0.45, 0.95), ManaFill, ManaBar, MANA_COSTS.get());
            bar(col, Color::srgb(0.95, 0.78, 0.25), AncientFill, LegacyHudVitals, ancient_bar_shown());
            let slot_row = |row: &mut ChildSpawnerCommands<'_>, slots: &[(Spell, &str)], size: f32| {
                for &(spell, key) in slots {
                    let c = spell_color(spell);
                    row.spawn((
                        Node {
                            width: px(size),
                            height: px(size * 0.65),
                            border: UiRect::all(px(2)),
                            flex_direction: FlexDirection::Column,
                            justify_content: JustifyContent::Center,
                            align_items: AlignItems::Center,
                            ..default()
                        },
                        BackgroundColor(Color::srgba(0.05, 0.05, 0.08, 0.7)),
                        BorderColor::all(Color::srgb(c.x, c.y, c.z)),
                        SlotFrame(spell),
                    ))
                    .with_children(|slot| {
                        slot.spawn((
                            Node { position_type: PositionType::Absolute, left: px(0), bottom: px(0), width: percent(100), height: percent(0), ..default() },
                            BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.65)),
                            SlotCooldown(spell),
                        ));
                        slot.spawn((Text::new(key), TextFont { font_size: 10.0.into(), ..default() }, TextColor(Color::srgb(0.9, 0.9, 0.7))));
                        slot.spawn((Text::new(spell.name()), TextFont { font_size: 8.0.into(), ..default() }, TextColor(Color::WHITE)));
                    });
                }
            };
            col.spawn((LegacyHudVitals, Node { flex_direction: FlexDirection::Row, margin: UiRect::top(px(6)), column_gap: px(3), ..default() }))
                .with_children(|row| slot_row(row, &shown_slots(&ROW1), 52.0));
            col.spawn((LegacyHudVitals, Node { flex_direction: FlexDirection::Row, margin: UiRect::top(px(3)), column_gap: px(3), ..default() }))
                .with_children(|row| {
                    slot_row(row, &shown_slots(&ROW2), 52.0);
                    // Ancient Magic is cut: no R slot (see `shown_slots`).
                    slot_row(row, &shown_slots(&[FINISHER]), 70.0);
                });
        });
    // Centre: crosshair and the banner.
    commands.spawn((
        Crosshair,
        Node { position_type: PositionType::Absolute, left: percent(50), top: percent(50), width: px(4), height: px(4), margin: UiRect::all(px(-2)), ..default() },
        BackgroundColor(Color::srgba(1.0, 1.0, 1.0, 0.8)),
    ));
    commands.spawn((
        Banner,
        Text::new(""),
        TextFont { font_size: 22.0.into(), ..default() },
        TextColor(Color::srgb(1.0, 0.85, 0.7)),
        TextShadow::default(),
        Node { position_type: PositionType::Absolute, top: percent(30), left: px(0), right: px(0), justify_content: JustifyContent::Center, ..default() },
        TextLayout::justify(Justify::Center),
    ));
}

fn update_bars(
    me: Query<&Vitals, With<LocalPlayer>>,
    mut hp: Single<&mut Node, (With<HpFill>, Without<ManaFill>, Without<AncientFill>)>,
    mut mana: Single<&mut Node, (With<ManaFill>, Without<HpFill>, Without<AncientFill>)>,
    mut ancient: Single<&mut Node, (With<AncientFill>, Without<HpFill>, Without<ManaFill>)>,
    mut text: Single<&mut Text, With<HpText>>,
    school: Option<Res<crate::school::SchoolView>>,
) {
    let v = me.single().copied().unwrap_or_default();
    let max_hp = school.as_deref().map_or(MAX_HEALTH.get(), |s| s.max_health());
    // Render lead v14: write only on change (a written Node re-lays-out its UI tree; render-71
    // counted ~23 Node changes a frame, mostly these bars and the spell-slot fills).
    let (w_hp, w_mana, w_anc) = (percent(100.0 * v.hp / max_hp), percent(100.0 * v.mana / MAX_MANA.get()), percent(0.0 * v.ancient / ANCIENT_MAX));
    if hp.width != w_hp {
        hp.width = w_hp;
    }
    if mana.width != w_mana {
        mana.width = w_mana;
    }
    if ancient.width != w_anc {
        ancient.width = w_anc;
    }
    // Ancient Magic is cut from the release: not shown.
    let s = if MANA_COSTS.get() { format!("{:.0} / {:.0}   mana {:.0}", v.hp, max_hp, v.mana) } else { format!("{:.0} / {:.0}", v.hp, max_hp) };
    if text.0 != s {
        text.0 = s;
    }
}

/// Spell feel G2: the mana bar follows `combat.mana_costs` (replicated: a server that turns mana
/// back on shows it again). `OPENHL_SPELL_MANA=1` on the server.
fn show_mana_bar(mut bars: Query<&mut Node, With<ManaBar>>) {
    let want = if MANA_COSTS.get() { Display::Flex } else { Display::None };
    for mut n in &mut bars {
        if n.display != want {
            n.display = want;
        }
    }
}

fn update_spell_bar(
    timeline: Res<LocalTimeline>,
    me: Query<(&Cooldowns, &Vitals, &CombatState), With<LocalPlayer>>,
    mut fills: Query<(&SlotCooldown, &mut Node)>,
    mut frames: Query<(&SlotFrame, &mut BackgroundColor)>,
) {
    let Ok((cd, vit, st)) = me.single() else { return };
    let tick = timeline.tick().0;
    for (slot, mut node) in &mut fills {
        let left = cooldown_left(cd, slot.0, tick).max(if cd.global_ready > tick { 0.15 } else { 0.0 });
        if node.height != percent(100.0 * left) {
            node.height = percent(100.0 * left);
        }
    }
    for (slot, mut bg) in &mut frames {
        let resourced = if slot.0 == Spell::AncientFinisher { vit.ancient >= ANCIENT_MAX } else { vit.mana >= mana_cost(slot.0) };
        let usable = st.can_cast(tick) && resourced;
        let c = if usable { Color::srgba(0.05, 0.05, 0.08, 0.7) } else { Color::srgba(0.25, 0.02, 0.02, 0.75) };
        if bg.0 != c {
            bg.0 = c;
        }
    }
}

fn update_banner(
    time: Res<Time<Real>>,
    timeline: Res<LocalTimeline>,
    cc: Res<CombatClient>,
    me: Query<&CombatState, With<LocalPlayer>>,
    mut banner: Single<&mut Text, With<Banner>>,
    mut cross: Single<&mut Visibility, With<Crosshair>>,
    cursor: Single<&bevy::window::CursorOptions, With<bevy::window::PrimaryWindow>>,
) {
    let tick = timeline.tick().0;
    let s = match me.single() {
        Ok(st) if st.knocked_out(tick) => {
            format!("KNOCKED OUT\nwaking up in the infirmary in {:.0} s", (st.ko_until - tick) as f32 / 60.0)
        }
        // With HL's screens on, these go to HL's own error banner (`hlui::hud`).
        _ if crate::hlui::enabled() => String::new(),
        Ok(st) if st.stunned(tick) => "Stunned".to_owned(),
        Ok(st) if st.disarm_until > tick => "Disarmed!".to_owned(),
        _ => match &cc.last_denied {
            Some((_, why, at)) if time.elapsed_secs() - at < 1.2 => why.clone(),
            _ => String::new(),
        },
    };
    if banner.0 != s {
        banner.0 = s;
    }
    // HL's own reticle (`hlui::combat`) replaces this dot unless `OPENHL_HLUI=0`.
    let want = if cursor.grab_mode != bevy::window::CursorGrabMode::None && !crate::hlui::enabled() { Visibility::Inherited } else { Visibility::Hidden };
    if **cross != want {
        **cross = want;
    }
}

/// M4b: HL's enemy health bar (players and NPCs never get one): a red bar with the enemy's
/// level in a badge on its left, over the head of an enemy that is in a fight or hurt,
/// tinted blue while its Protego is up; gone once it is defeated.
#[derive(Component)]
struct Overhead {
    avatar: Entity,
    fill: Entity,
}

fn spawn_overhead(
    mut commands: Commands,
    new: Query<(Entity, &RemoteAvatar), Added<RemoteAvatar>>,
    creatures: Query<&shared::enemy::Creature>,
) {
    // HL's own enemy callout / boss meter draw these (`hlui::combat`, authenticity pass).
    if crate::hlui::enabled() {
        return;
    }
    for (av, a) in &new {
        let Ok(c) = creatures.get(a.data) else { continue };
        if !c.hostile {
            continue;
        }
        let mut fill = Entity::PLACEHOLDER;
        let bar = commands
            .spawn((
                Node { position_type: PositionType::Absolute, flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(3), ..default() },
                Visibility::Hidden,
            ))
            .with_children(|row| {
                // Level badge.
                row.spawn((
                    Node { width: px(18), height: px(14), border: UiRect::all(px(1)), justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
                    BackgroundColor(Color::srgba(0.06, 0.04, 0.03, 0.85)),
                    BorderColor::all(Color::srgb(0.78, 0.62, 0.3)),
                ))
                .with_children(|b| {
                    b.spawn((Text::new(c.level.max(1).to_string()), TextFont { font_size: 10.0.into(), ..default() }, TextColor(Color::srgb(0.95, 0.85, 0.6))));
                });
                // The bar.
                row.spawn((
                    Node { width: px(90), height: px(7), border: UiRect::all(px(1)), ..default() },
                    BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.65)),
                    BorderColor::all(Color::srgba(0.9, 0.85, 0.75, 0.6)),
                ))
                .with_children(|b| {
                    fill = b.spawn((Node { width: percent(100), height: percent(100), ..default() }, BackgroundColor(Color::srgb(0.78, 0.1, 0.07)))).id();
                });
            })
            .id();
        commands.entity(bar).insert(Overhead { avatar: av, fill });
    }
}

fn cleanup_overhead(mut commands: Commands, bars: Query<(Entity, &Overhead)>, avatars: Query<(), With<RemoteAvatar>>) {
    for (e, o) in &bars {
        if !avatars.contains(o.avatar) {
            commands.entity(e).try_despawn();
        }
    }
}

fn place_overhead(
    render_tick: Res<RenderTick>,
    art: Option<Res<super::creatures::CreatureArt>>,
    cam: Query<(&Camera, &GlobalTransform), With<OrbitCam>>,
    avatars: Query<(&GlobalTransform, &RemoteAvatar)>,
    data: Query<(&Vitals, &CombatState, &shared::enemy::Creature, &shared::enemy::CreatureState)>,
    mut bars: Query<(&Overhead, &mut Node, &mut Visibility)>,
    mut fills: Query<(&mut Node, &mut BackgroundColor), Without<Overhead>>,
) {
    let Ok((camera, cam_tf)) = cam.single() else { return };
    for (o, mut node, mut vis) in &mut bars {
        let Ok((gt, av)) = avatars.get(o.avatar) else { continue };
        let Ok((v, st, c, cs)) = data.get(av.data) else { continue };
        let ko = st.knocked_out(render_tick.0.max(0.0) as u32) || cs.phase == shared::enemy::Phase::Defeated;
        let hurt = v.hp < c.max_hp - 0.5;
        let above = art.as_ref().map_or(2.0, |a| a.bar_above_body(&c.kind));
        let head = gt.translation() + Vec3::Y * above;
        let mut shown = false;
        if !ko
            && (cs.in_combat() || hurt)
            && head.distance(cam_tf.translation()) < 45.0
            && let Ok(p) = camera.world_to_viewport(cam_tf, head)
        {
            node.left = px(p.x - 55.0);
            node.top = px(p.y - 8.0);
            shown = true;
        }
        let want = if shown { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
        if let Ok((mut f, mut col)) = fills.get_mut(o.fill) {
            let w = percent(100.0 * (v.hp / c.max_hp.max(1.0)).clamp(0.0, 1.0));
            if f.width != w {
                f.width = w;
            }
            let want = if st.protego { super::combat::shield_colour(st.shield).unwrap_or(Color::srgb(0.35, 0.65, 1.0)) } else { Color::srgb(0.78, 0.1, 0.07) };
            if col.0 != want {
                col.0 = want;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    /// Spell feel G2: no mana (HL): the spawned mana bar is hidden and stays hidden.
    #[test]
    fn mana_bar_hidden_without_mana_costs() {
        if MANA_COSTS.get() {
            return;
        }
        let mut world = World::new();
        world.run_system_once(spawn_hud).expect("system params valid");
        world.run_system_once(show_mana_bar).expect("system params valid");
        let mut bars = world.query_filtered::<&Node, With<ManaBar>>();
        let shown: Vec<Display> = bars.iter(&world).map(|n| n.display).collect();
        assert_eq!(shown, vec![Display::None]);
    }

    #[test]
    fn cut_finisher_slot_is_not_shown() {
        assert!(!player_castable(FINISHER.0), "Ancient Magic is cut: player_castable must refuse it");
        assert!(shown_slots(&[FINISHER]).is_empty());
        assert!(!ancient_bar_shown());
        // Every castable slot stays.
        assert_eq!(shown_slots(&ROW1), ROW1.to_vec());
        assert_eq!(shown_slots(&ROW2), ROW2.to_vec());
    }

    #[test]
    fn spawned_hud_has_no_r_slot_and_hides_the_ancient_bar() {
        let mut world = World::new();
        world.run_system_once(spawn_hud).expect("system params valid");
        let mut frames = world.query::<&SlotFrame>();
        let spells: Vec<Spell> = frames.iter(&world).map(|f| f.0).collect();
        assert_eq!(spells.len(), ROW1.len() + ROW2.len());
        assert!(!spells.contains(&Spell::AncientFinisher));
        assert!(!spells.contains(&Spell::AncientThrow));
        let mut texts = world.query::<&Text>();
        assert!(texts.iter(&world).all(|t| t.0 != "R"), "no R key prompt");
        // The Ancient bar is still built (update_bars binds to it) but its frame is hidden.
        let mut fill = world.query_filtered::<&ChildOf, With<AncientFill>>();
        let parent = fill.single(&world).expect("one Ancient bar").parent();
        assert_eq!(world.get::<Node>(parent).expect("bar frame").display, Display::None);
        // Health and mana frames stay shown.
        let mut hp = world.query_filtered::<&ChildOf, With<HpFill>>();
        let hp_parent = hp.single(&world).expect("one HP bar").parent();
        assert_eq!(world.get::<Node>(hp_parent).expect("bar frame").display, Display::Flex);
        // rc108: the "100 / 100" text goes with the hand-built bars once HL's HUD is up.
        let mut hp_text = world.query_filtered::<(), (With<HpText>, With<LegacyHudVitals>)>();
        assert_eq!(hp_text.iter(&world).count(), 1);
    }
}
