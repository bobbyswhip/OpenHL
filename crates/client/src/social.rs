//! Player social actions, client side (`shared::social`, server `crate::social` there): emotes,
//! sitting, and the interaction clips other players see. Every clip is HL's own (`biped.ron`
//! `emote_*`, `interact_*`, `door_push_*`, `sit_player_idle`, the `Sit*` states).
//!
//! - **Emotes**: `T` opens a small emote menu (HL has no emote widget, so it is HL's details-panel
//!   back and frame with HL's fonts, `ui_theme::spawn_panel`); `1`-`9`, `0` pick, `Esc` / `T`
//!   close. Chat commands `/wave`, `/cheer`, ..., `/e <name>`, `/sit`, `/stand` do the same
//!   (`hlui::chat` hands them here instead of to the server's chat). The server replicates the
//!   emote in `Social`; every client, ours included, plays it from there. Moving cuts it
//!   (`anim::runtime::idle_fidgets`).
//! - **Sitting**: `Z` sits on the nearest free seat place (the server picks and claims it) or
//!   stands up; moving, jumping or dodging stands up too. The owner's `Seated` mirrors
//!   `Social::seated`; everyone else sees the seated bit of `NetState`. Once the enter clip has
//!   played, players hold HL's bench idle (`HU_STN_SIT_Bench_Idle`).
//! - **Interaction clips**: an E press on a chest, a collectible or a Merlin trial pulley plays
//!   HL's open-chest / pick-up / interact clip on our body at once and tells the server, which
//!   relays it to everyone else; door pushes (`crate::traverse`) are relayed the same way. A
//!   harvest the server grants plays the pick-up too: on our body from its reply, on everyone
//!   else's screen from the server's relay.
//!
//! Env escapes (docs/properties/env-escapes.md): `OPENHL_EMOTES=0`, `OPENHL_PLAYER_SIT=0`,
//! `OPENHL_INTERACT_CLIPS=0`.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use lightyear::prelude::{Connected, MessageSender};
use shared::{
    Locomotion, Seated,
    net::{NetLoco, PlayerName, ReliableChannel},
    social::{EMOTES, Interact, Social, SocialRequest, emote, env_on},
};

use crate::{
    anim::{AnimOverlay, AnimSet},
    bindings::{Act, key},
    camera::{InputBlocked, LocalPlayer},
    net::{NetClient, avatar::RemoteAvatar},
    objects::{InteractAction, InteractKind, InteractRequest, InteractState, behave::DoorPush},
    ui_theme::{FontRole, UiTheme, spawn_panel},
};

/// The player bench idle held once the sit-enter clip has played.
const SIT_HOLD: &str = "sit_player_idle";
/// Seconds after sitting before [`SIT_HOLD`] blends in (HL's bench enter is ~1.3 s).
const SIT_HOLD_AFTER_S: f32 = 1.2;

/// Which parts are on (env, read once).
#[derive(Resource, Clone, Copy, Debug)]
pub struct SocialSwitches {
    pub emotes: bool,
    pub sit: bool,
    pub interact: bool,
}

impl Default for SocialSwitches {
    fn default() -> Self {
        Self { emotes: env_on("OPENHL_EMOTES"), sit: env_on("OPENHL_PLAYER_SIT"), interact: env_on("OPENHL_INTERACT_CLIPS") }
    }
}

/// Requests waiting to go to the server (keys, the menu, chat commands, bot steps).
#[derive(Resource, Default)]
pub struct PendingSocial(pub Vec<SocialRequest>);

/// A chat line that is a social command (`/wave`, `/sit`), if that part is on.
pub fn intercept(line: &str) -> Option<SocialRequest> {
    let req = shared::social::chat_command(line)?;
    let sw = SocialSwitches::default();
    match req {
        SocialRequest::Emote(_) if sw.emotes => Some(req),
        SocialRequest::Sit | SocialRequest::Stand if sw.sit => Some(req),
        _ => None,
    }
}

/// Headless and windowed: sends [`PendingSocial`] and logs what other players do.
pub struct SocialNetPlugin;

impl Plugin for SocialNetPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SocialSwitches>()
            .init_resource::<PendingSocial>()
            .add_systems(Update, (send_pending, log_remote).in_set(crate::net::NetSet));
    }
}

/// Windowed: [`SocialNetPlugin`] + keys, emote menu, the clips on the bodies.
pub struct SocialClientPlugin;

impl Plugin for SocialClientPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(SocialNetPlugin)
            .add_message::<InteractRequest>()
            .add_message::<DoorPush>()
            .init_resource::<EmoteMenu>()
            .add_systems(PreUpdate, menu_keys.after(bevy::input::InputSystems))
            .add_systems(Update, (play_social, sync_local_seated, mark_player_rigs, sit_holds, interact_clips, gather_clips, menu_render).chain().in_set(crate::net::NetSet));
    }
}

/// The clip for a gathering reply: the bend-down pick for a harvest the server granted (the server
/// relays the same clip to everyone else, `server::social::relay_gather`). Not HL's loot pick-up:
/// that is a standing hand flick that never reaches the plant.
fn gather_clip(r: &shared::gathering::GatherResult) -> Option<Interact> {
    (r.ok && r.action == "harvest").then_some(Interact::Harvest)
}

/// Our granted harvests play the pick on our body (on foot, not seated, as the server's relay).
fn gather_clips(
    mut commands: Commands,
    sw: Res<SocialSwitches>,
    view: Option<Res<crate::gathering::CraftView>>,
    me: Query<(Entity, &Locomotion, &Seated), With<LocalPlayer>>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut seen: Local<Option<f32>>,
) {
    let Some((r, at)) = view.as_ref().filter(|v| v.is_changed()).and_then(|v| v.last.as_ref()) else { return };
    if seen.replace(*at) == Some(*at) || !sw.interact {
        return;
    }
    let Some(act) = gather_clip(r) else { return };
    let Ok((me, loco, seated)) = me.single() else { return };
    if loco.mode != shared::flight::MoveMode::Ground || seated.0 {
        return;
    }
    if let Some(anim) = anim_of(me, &children, &sets) {
        play_overlay(&mut commands, anim, &mut overlays, act.overlay());
    }
}

fn send_pending(mut pending: ResMut<PendingSocial>, mut client: Query<&mut MessageSender<SocialRequest>, (With<NetClient>, With<Connected>)>) {
    if pending.0.is_empty() {
        return;
    }
    let Ok(mut tx) = client.single_mut() else {
        pending.0.clear();
        return;
    };
    for r in pending.0.drain(..) {
        info!("social: request {r:?}");
        tx.send::<ReliableChannel>(r);
    }
}

/// `social: saw <name> ...` lines for every other player's emote, interaction and sit / stand
/// (headless bots and the tester read them).
fn log_remote(
    social: Query<(Entity, &Social, Option<&PlayerName>), (Changed<Social>, Without<LocalPlayer>)>,
    locos: Query<(Entity, &NetLoco, Option<&PlayerName>), (Changed<NetLoco>, With<Social>, Without<LocalPlayer>)>,
    mut seen: Local<HashMap<Entity, (u8, u8)>>,
    mut sat: Local<HashMap<Entity, bool>>,
) {
    for (e, s, name) in &social {
        let who = name.map_or("?", |n| n.0.as_str());
        let prev = seen.insert(e, (s.emote_seq, s.act_seq));
        let Some((pe, pa)) = prev else { continue };
        if pe != s.emote_seq {
            info!("social: saw {who} emote {}", emote(s.emote).map_or("?", |d| d.name));
        }
        if pa != s.act_seq {
            info!("social: saw {who} interact {:?}", Interact::from_u8(s.act));
        }
    }
    for (e, l, name) in &locos {
        if sat.insert(e, l.seated).is_some_and(|was| was != l.seated) {
            info!("social: saw {} {}", name.map_or("?", |n| n.0.as_str()), if l.seated { "sit down" } else { "stand up" });
        }
    }
}

/// The entity carrying the animation machine under `body` (itself or a descendant).
fn anim_of(body: Entity, children: &Query<&Children>, sets: &Query<(), With<AnimSet>>) -> Option<Entity> {
    std::iter::once(body).chain(children.iter_descendants(body)).find(|d| sets.contains(*d))
}

fn play_overlay(commands: &mut Commands, anim: Entity, overlays: &mut Query<&mut AnimOverlay>, name: &str) {
    match overlays.get_mut(anim) {
        Ok(mut o) => o.play = Some(name.to_owned()),
        Err(_) => {
            commands.entity(anim).try_insert(AnimOverlay { play: Some(name.to_owned()), hold: None });
        }
    }
}

/// The body drawing replicated player `e` (our own entity, or a remote player's avatar).
fn body_of(e: Entity, local: bool, avatars: &Query<(Entity, &RemoteAvatar)>) -> Option<Entity> {
    if local { Some(e) } else { avatars.iter().find(|(_, a)| a.data == e).map(|(av, _)| av) }
}

/// Plays every player's new emote (ours too: the server's echo) and other players' interactions.
fn play_social(
    mut commands: Commands,
    sw: Res<SocialSwitches>,
    changed: Query<(Entity, &Social, Has<LocalPlayer>), Changed<Social>>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut seen: Local<HashMap<Entity, (u8, u8)>>,
) {
    for (e, s, local) in &changed {
        let Some((pe, pa)) = seen.insert(e, (s.emote_seq, s.act_seq)) else { continue };
        let Some(anim) = body_of(e, local, &avatars).and_then(|b| anim_of(b, &children, &sets)) else { continue };
        if pe != s.emote_seq
            && sw.emotes
            && let Some(def) = emote(s.emote)
        {
            play_overlay(&mut commands, anim, &mut overlays, def.overlay);
        }
        // Our own interactions already played when we did them.
        if pa != s.act_seq
            && !local
            && sw.interact
            && let Some(act) = Interact::from_u8(s.act)
        {
            play_overlay(&mut commands, anim, &mut overlays, act.overlay());
        }
    }
}

/// The owner's predicted body sits when the server says so.
fn sync_local_seated(sw: Res<SocialSwitches>, mut q: Query<(&Social, &mut Seated), (With<LocalPlayer>, Changed<Social>)>) {
    if !sw.sit {
        return;
    }
    for (s, mut seated) in &mut q {
        if seated.0 != s.seated {
            seated.0 = s.seated;
        }
    }
}

/// Marks the animation entity of every player body (ours and remote players', not NPCs), so the
/// sit hold only ever touches players.
#[derive(Component)]
struct PlayerRig;

fn mark_player_rigs(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    players: Query<(Entity, Has<LocalPlayer>), With<Social>>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    marked: Query<(), With<PlayerRig>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    for (e, local) in &players {
        if let Some(anim) = body_of(e, local, &avatars).and_then(|b| anim_of(b, &children, &sets))
            && !marked.contains(anim)
        {
            commands.entity(anim).try_insert(PlayerRig);
        }
    }
}

/// Holds HL's bench idle on a seated player once the enter clip has played; lets go on standing.
fn sit_holds(
    mut commands: Commands,
    sw: Res<SocialSwitches>,
    time: Res<Time>,
    mut rigs: Query<(Entity, &Locomotion, Option<&mut AnimOverlay>), With<PlayerRig>>,
    mut since: Local<HashMap<Entity, f32>>,
) {
    if !sw.sit {
        return;
    }
    let now = time.elapsed_secs();
    for (e, loco, overlay) in &mut rigs {
        let held = overlay.as_ref().is_some_and(|o| o.hold.as_deref() == Some(SIT_HOLD));
        if !loco.seated {
            since.remove(&e);
            if held && let Some(mut o) = overlay {
                o.hold = None;
            }
            continue;
        }
        let t0 = *since.entry(e).or_insert(now);
        if now - t0 < SIT_HOLD_AFTER_S || held {
            continue;
        }
        match overlay {
            Some(mut o) if o.hold.is_none() => o.hold = Some(SIT_HOLD.to_owned()),
            Some(_) => {}
            None => {
                commands.entity(e).try_insert(AnimOverlay { play: None, hold: Some(SIT_HOLD.to_owned()) });
            }
        }
    }
}

/// HL's clip for an E press on this kind of object.
fn clip_for(kind: InteractKind, locked: bool) -> Option<Interact> {
    match kind {
        InteractKind::Chest if !locked => Some(Interact::Chest),
        InteractKind::Collectible => Some(Interact::Pickup),
        InteractKind::Trial => Some(Interact::Lever),
        _ => None,
    }
}

/// Our E presses (chest, collectible, trial pulley): the clip on our body now, and the server
/// relays it. Door pushes are already played by `crate::traverse`; they are only relayed.
fn interact_clips(
    mut commands: Commands,
    sw: Res<SocialSwitches>,
    mut reqs: MessageReader<InteractRequest>,
    mut pushes: MessageReader<DoorPush>,
    objs: Query<&InteractState>,
    me: Query<(Entity, &Locomotion, &Seated), With<LocalPlayer>>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut pending: ResMut<PendingSocial>,
) {
    if !sw.interact {
        reqs.clear();
        pushes.clear();
        return;
    }
    let Ok((me, loco, seated)) = me.single() else {
        reqs.clear();
        pushes.clear();
        return;
    };
    let on_foot = loco.mode == shared::flight::MoveMode::Ground && !seated.0;
    for r in reqs.read() {
        if !matches!(r.action, InteractAction::Use) || !on_foot {
            continue;
        }
        let Some(act) = objs.get(r.object).ok().and_then(|s| clip_for(s.kind, s.locked)) else { continue };
        if let Some(anim) = anim_of(me, &children, &sets) {
            play_overlay(&mut commands, anim, &mut overlays, act.overlay());
        }
        pending.0.push(SocialRequest::Act(act));
    }
    if let Some(p) = pushes.read().last()
        && on_foot
        && loco.grounded
    {
        pending.0.push(SocialRequest::Act(if p.right_hand { Interact::DoorRight } else { Interact::DoorLeft }));
    }
}

// ---------------------------------------------------------------------------
// Keys and the emote menu
// ---------------------------------------------------------------------------

#[derive(Resource, Default)]
pub struct EmoteMenu {
    pub open: bool,
    root: Option<Entity>,
    dirty: bool,
}

const DIGITS: [KeyCode; 10] = [
    KeyCode::Digit1,
    KeyCode::Digit2,
    KeyCode::Digit3,
    KeyCode::Digit4,
    KeyCode::Digit5,
    KeyCode::Digit6,
    KeyCode::Digit7,
    KeyCode::Digit8,
    KeyCode::Digit9,
    KeyCode::Digit0,
];

/// `T` menu, digits pick, `Z` sit / stand, moving stands up.
fn menu_keys(
    mut keys: ResMut<ButtonInput<KeyCode>>,
    sw: Res<SocialSwitches>,
    mut menu: ResMut<EmoteMenu>,
    blocked: Option<Res<InputBlocked>>,
    chat: Option<Res<crate::hlui::chat::HlChat>>,
    mut pending: ResMut<PendingSocial>,
    mut local: Query<&mut Seated, With<LocalPlayer>>,
) {
    let busy = blocked.is_some_and(|b| b.0) || chat.is_some_and(|c| c.typing);
    if busy {
        if menu.open {
            menu.open = false;
            menu.dirty = true;
        }
        return;
    }
    let Ok(mut seated) = local.single_mut() else { return };
    if sw.emotes && keys.just_pressed(key(Act::Emote)) {
        keys.clear_just_pressed(key(Act::Emote));
        menu.open = !menu.open;
        menu.dirty = true;
    }
    if menu.open {
        if keys.just_pressed(KeyCode::Escape) {
            keys.clear_just_pressed(KeyCode::Escape);
            menu.open = false;
            menu.dirty = true;
        }
        for (i, k) in DIGITS.iter().enumerate() {
            if keys.just_pressed(*k) {
                // Consumed: the digit casts no spell while the menu is up.
                keys.clear_just_pressed(*k);
                if i < EMOTES.len() {
                    pending.0.push(SocialRequest::Emote(i as u8 + 1));
                }
                menu.open = false;
                menu.dirty = true;
                break;
            }
        }
    }
    if !sw.sit {
        return;
    }
    if keys.just_pressed(key(Act::Sit)) {
        if seated.0 {
            seated.0 = false;
            pending.0.push(SocialRequest::Stand);
        } else {
            pending.0.push(SocialRequest::Sit);
        }
        return;
    }
    // Moving stands up at once (the server does the same on the input).
    if seated.0 && [Act::Forward, Act::Back, Act::Left, Act::Right, Act::Jump, Act::Dodge].into_iter().any(|a| keys.just_pressed(key(a))) {
        seated.0 = false;
        pending.0.push(SocialRequest::Stand);
    }
}

/// The emote menu: HL's details-panel back and frame, a gold title and one row per emote.
fn menu_render(mut commands: Commands, mut menu: ResMut<EmoteMenu>, theme: Option<Res<UiTheme>>, win: Query<&Window, With<PrimaryWindow>>) {
    if !menu.dirty {
        return;
    }
    let Some(theme) = theme.filter(|t| t.settled()) else { return };
    menu.dirty = false;
    if let Some(r) = menu.root.take() {
        commands.entity(r).try_despawn();
    }
    if !menu.open {
        return;
    }
    let dpi = win.single().map(|w| (w.resolution.height() / 1080.0).clamp(0.6, 3.0)).unwrap_or(1.0);
    let root = commands
        .spawn((
            Node { position_type: PositionType::Absolute, right: px(60.0 * dpi), top: Val::Percent(30.0), ..default() },
            GlobalZIndex(9),
            Name::new("Emote menu"),
        ))
        .id();
    menu.root = Some(root);
    let pad = 22.0 * dpi;
    let panel = spawn_panel(
        &mut commands,
        root,
        &theme,
        Node { flex_direction: FlexDirection::Column, padding: UiRect::all(px(pad)), row_gap: px(4.0 * dpi), min_width: px(240.0 * dpi), ..default() },
    );
    commands.spawn((theme.text("Emotes", 22.0 * dpi, theme.gold, FontRole::Header), ChildOf(panel)));
    for (i, e) in EMOTES.iter().enumerate() {
        let k = if i == 9 { 0 } else { i + 1 };
        commands.spawn((theme.text(format!("{k}   {}", e.label), 17.0 * dpi, theme.text, FontRole::Body), ChildOf(panel)));
    }
    let sit = crate::bindings::key_label(key(Act::Sit));
    commands.spawn((theme.text(format!("{sit}   Sit / stand"), 15.0 * dpi, theme.dim, FontRole::BodyItalic), ChildOf(panel)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_for_objects() {
        assert_eq!(clip_for(InteractKind::Chest, false), Some(Interact::Chest));
        assert_eq!(clip_for(InteractKind::Chest, true), None);
        assert_eq!(clip_for(InteractKind::Collectible, false), Some(Interact::Pickup));
        assert_eq!(clip_for(InteractKind::Trial, false), Some(Interact::Lever));
        assert_eq!(clip_for(InteractKind::Door, false), None);
    }

    /// Trailer shoot: gathering played nothing. A granted harvest plays the bend-down pick (rc188: not
    /// the standing loot flick); a refusal or another gathering reply does not.
    #[test]
    fn granted_harvest_plays_the_pick_up() {
        let r = |ok: bool, action: &str| shared::gathering::GatherResult { ok, action: action.into(), ..default() };
        assert_eq!(gather_clip(&r(true, "harvest")), Some(Interact::Harvest));
        assert_eq!(gather_clip(&r(false, "harvest")), None);
        assert_eq!(gather_clip(&r(true, "brew")), None);
    }

    #[test]
    fn chat_intercepts_social_commands_only() {
        assert_eq!(intercept("/wave"), Some(SocialRequest::Emote(1)));
        assert_eq!(intercept("/sit"), Some(SocialRequest::Sit));
        assert_eq!(intercept("/w bob hi"), None);
        assert_eq!(intercept("hello"), None);
    }

    /// Every new system initialises in a World without query access conflicts.
    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        world.init_resource::<SocialSwitches>();
        world.init_resource::<PendingSocial>();
        world.init_resource::<EmoteMenu>();
        world.init_resource::<Messages<InteractRequest>>();
        world.init_resource::<Messages<DoorPush>>();
        let mut schedule = Schedule::default();
        schedule.add_systems((send_pending, log_remote, play_social, sync_local_seated, mark_player_rigs, sit_holds, interact_clips, gather_clips, menu_render, menu_keys));
        schedule.initialize(&mut world).expect("social systems initialise");
    }
}
