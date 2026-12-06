//! Windowed rendering of remote players (M3): one avatar entity per replicated
//! remote player, drawn at its interpolated [`RemoteView`] as an HL character built
//! from its replicated look (M4 `appearance`, decoded from the install) and the
//! same data-driven animation state machine as the local player (fed a
//! `Locomotion` built from the interpolated velocity / grounded flag), plus a
//! name tag and a one-line online status.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use bevy::prelude::*;
use shared::{
    Locomotion,
    enemy::Creature,
    net::{Npc, PlayerName},
};

use super::{NetSettings, NetStatus, RemoteView};
use crate::{
    anim::AnimSm,
    camera::OrbitCam,
    play::{CharacterVisual, PlayerMesh, PlayerVisual, spawn_character_visual},
};

pub struct AvatarPlugin;

impl Plugin for AvatarPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            super::hud::CombatHudPlugin,
            super::wand::WandPlugin,
            super::doors::NetDoorsPlugin,
            super::creatures::CreaturesPlugin,
            super::vignette::VignettePlugin,
            crate::floo::FlooPlugin,
            crate::dungeons::DungeonsPlugin,
            crate::collect::CollectPlugin,
            crate::inventory::InventoryClientPlugin,
            crate::worldfx::WorldFxPlugin,
            crate::utility::UtilityPlugin,
            crate::spelldoors::SpellDoorsPlugin,
            // NPC schedules & ambient life (docs/design/npc-schedules.md, ambient-life.md).
            super::npcs::NpcLifePlugin,
            // Potions, gathering & magical beasts (docs/design/potions-gathering.md).
            crate::gathering::GatheringClientPlugin,
            // School life (docs/design/progression.md §1A).
            crate::school::SchoolClientPlugin,
        ))
        // Player emotes, sitting and interaction clips (shared::social).
        .add_plugins(crate::social::SocialClientPlugin)
        // Stream G: the salon / Ollivanders open the creator; owned wardrobe follows the server.
        .add_plugins(crate::restyle::RestylePlugin)
        // Flying Keys (HL COM_19): the server's shared keys, HL clips, the slap.
        .add_plugins(crate::flykeys::FlyingKeysClientPlugin)
        // Quests / achievements / collections (docs/design/rp-loop.md); the screens are `hlui`'s.
        .add_plugins(crate::quests::QuestNetPlugin)
            .add_systems(
            Update,
            (spawn_avatars, cleanup_avatars, drive_avatars, sync_avatar_visuals, reveal_animated, status_line).chain().in_set(super::NetSet),
        )
        // After the camera has moved this frame.
        .add_systems(PostUpdate, (seated_heads, name_tags).chain().after(bevy::transform::TransformSystems::Propagate).in_set(super::NetSet));
        // The launcher's app arms the client later (`net::arm`): its status line appears then.
        if app.world().contains_resource::<super::NetDeferred>() {
            app.add_systems(Update, (spawn_status_line, hide_stream_overlay).run_if(resource_added::<super::NetSettings>).before(super::NetSet));
        } else {
            app.add_systems(Startup, (spawn_status_line, hide_stream_overlay));
        }
    }
}

/// Rendered stand-in for the replicated remote player `data`.
#[derive(Component)]
pub struct RemoteAvatar {
    pub data: Entity,
}

/// On the replicated entity: its avatar exists.
#[derive(Component)]
struct HasAvatar;

#[derive(Component)]
struct NameTag {
    avatar: Entity,
}

#[derive(Component)]
struct StatusLine;

/// On a remote visual until its animation state machine is attached.
#[derive(Component)]
struct AwaitingAnim {
    since: f32,
    name: String,
    /// Capsule stand-in (no character mesh): nothing to animate.
    capsule: bool,
}

/// Shows remote visuals once animated. The machine sits on the visual itself
/// (the plain character glb) or, once M4's builder has adopted the visual, on its
/// `AvatarRig` child, so the whole subtree is searched.
fn reveal_animated(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut q: Query<(Entity, &AwaitingAnim, &mut Visibility)>,
    children: Query<&Children>,
    animated: Query<(), With<AnimSm>>,
) {
    let now = time.elapsed_secs();
    for (e, wait, mut vis) in &mut q {
        let waited = now - wait.since;
        let ready = wait.capsule || animated.contains(e) || children.iter_descendants(e).any(|d| animated.contains(d));
        if ready || waited > 10.0 {
            if ready {
                info!("net: remote avatar \"{}\" animated {:.0} ms after spawn", wait.name, waited * 1000.0);
            } else {
                warn!("net: remote avatar \"{}\" still not animated after {waited:.0} s; showing it anyway", wait.name);
            }
            *vis = Visibility::Inherited;
            commands.entity(e).remove::<AwaitingAnim>();
        }
    }
}

fn spawn_avatars(
    mut commands: Commands,
    time: Res<Time<Real>>,
    new: Query<(Entity, &PlayerName, &RemoteView, Option<&Npc>, Option<&Creature>, Option<&shared::appearance::Appearance>), Without<HasAvatar>>,
    mesh: Res<PlayerMesh>,
    art: Res<super::creatures::CreatureArt>,
    creature_meshes: Res<super::creatures::CreatureMeshes>,
    mut npc_looks: ResMut<super::npcs::NpcLooks>,
    catalog: Option<Res<crate::appearance::catalog::Catalog>>,
    assets: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    cams: Query<&GlobalTransform, With<OrbitCam>>,
) {
    let cam = cams.iter().next().map(|t| t.translation());
    for (e, name, view, npc, creature, appearance) in &new {
        let av = commands
            .spawn((
                Name::new(format!("Remote {}", name.0)),
                RemoteAvatar { data: e },
                Transform::from_translation(view.pos).with_rotation(view.rot),
                Visibility::default(),
                view.locomotion(),
            ))
            .id();
        // M4b: a creature draws as its kind's HL mesh (the student when it isn't exported).
        let creature_visual = creature
            .and_then(|c| super::creatures::spawn_visual(&mut commands, &assets, &art, &creature_meshes, av, e, c))
            // An NPC with its own HL mesh (the ghosts' one-off meshes, docs/design/npc-schedules.md).
            .or_else(|| npc.and_then(|n| super::npcs::spawn_look_visual(&mut commands, &assets, &mut npc_looks, catalog.as_deref(), av, n)))
            // Other NPCs: their modular look through the same NPC path (crowd tiers).
            .or_else(|| npc.zip(appearance).and_then(|(n, a)| super::npcs::spawn_modular_look(&mut commands, &assets, &mut npc_looks, catalog.as_deref(), av, n, a)));
        if let (Some(c), None) = (creature, creature_visual) {
            warn!("net: no mesh for creature kind {}; drawing it as a student", c.kind);
        }
        let visual = creature_visual.unwrap_or_else(|| spawn_character_visual(&mut commands, av, &mesh.0, &assets, &mut meshes, &mut materials, false));
        // Hidden until the animation machine drives it: never a bind-pose frame.
        commands.entity(visual).insert((
            Visibility::Hidden,
            AwaitingAnim { since: time.elapsed_secs(), name: name.0.clone(), capsule: crate::play::capsule_fallback(&mesh.0) && creature_visual.is_none() },
        ));
        // M4a: NPCs carry no name tag (players are the ones worth naming); nor do M4b creatures.
        // With HL's screens on, players get HL's callout name plate instead (`hlui::combat`).
        if npc.is_none() && creature.is_none() && !crate::hlui::enabled() {
            commands.spawn((
                NameTag { avatar: av },
            Text::new(name.0.clone()),
            TextFont { font_size: 14.0.into(), ..default() },
            TextColor(Color::srgb(0.95, 0.92, 0.75)),
            TextShadow::default(),
            Node { position_type: PositionType::Absolute, ..default() },
            Visibility::Hidden,
            ));
        }
        commands.entity(e).try_insert(HasAvatar);
        match (npc, creature) {
            (Some(n), _) => info!("net: npc \"{}\" ({}) appears at ({:.1}, {:.1}, {:.1}), {:.0} m away", name.0, n.activity, view.pos.x, view.pos.y, view.pos.z, cam.map_or(-1.0, |c| c.distance(view.pos))),
            (_, Some(c)) => info!(
                "net: {} \"{}\" ({}, {}) appears at ({:.1}, {:.1}, {:.1})",
                if c.hostile { "enemy" } else { "wildlife" },
                name.0,
                c.def,
                c.kind,
                view.pos.x,
                view.pos.y,
                view.pos.z
            ),
            _ => info!("net: remote player \"{}\" appears at ({:.1}, {:.1}, {:.1})", name.0, view.pos.x, view.pos.y, view.pos.z),
        }
    }
}

/// Player left (or moved out of interest range): drop its avatar and tag. An NPC body on screen
/// fades out first (`npcs::fade`), then goes.
fn cleanup_avatars(
    mut commands: Commands,
    avatars: Query<(Entity, &RemoteAvatar, Option<&Name>, &Transform), Without<super::npcs::fade::FadeOut>>,
    cams: Query<&GlobalTransform, With<OrbitCam>>,
    data: Query<(), With<RemoteView>>,
    tags: Query<(Entity, &NameTag)>,
    children: Query<&Children>,
    looks: Query<&InheritedVisibility, With<super::npcs::NpcLookVisual>>,
) {
    let cam = cams.iter().next().map(|t| t.translation());
    for (av, a, name, tf) in &avatars {
        if data.get(a.data).is_err() {
            let drawn = super::npcs::fade::drawn(av, &children, &looks);
            info!("net: {} left, {:.0} m away{}", name.map_or("remote player", |n| n.as_str()), cam.map_or(-1.0, |c| c.distance(tf.translation)), if drawn { " (drawn: fading out)" } else { "" });
            if drawn {
                commands.entity(av).try_insert(super::npcs::fade::FadeOut::despawn());
                continue;
            }
            commands.entity(av).try_despawn();
            for (t, tag) in &tags {
                if tag.avatar == av {
                    commands.entity(t).try_despawn();
                }
            }
        }
    }
}

fn drive_avatars(mut avatars: Query<(&RemoteAvatar, &mut Transform, &mut Locomotion)>, views: Query<&RemoteView>) {
    for (a, mut tf, mut loco) in &mut avatars {
        let Ok(v) = views.get(a.data) else { continue };
        // Only on change: a written Transform re-propagates the avatar's whole subtree (an NPC's
        // ~340-bone rig and its pieces) every frame even when it stands still
        // (docs/design/npc-schedules.md §5).
        if tf.translation != v.pos || tf.rotation != v.rot {
            tf.translation = v.pos;
            tf.rotation = v.rot;
        }
        loco.set_if_neq(v.locomotion());
    }
}

/// The animation machine reads `Locomotion` on the visual (child) entity.
fn sync_avatar_visuals(
    bodies: Query<&Locomotion, (With<RemoteAvatar>, Without<CharacterVisual>)>,
    mut visuals: Query<(&ChildOf, &mut Locomotion), (With<CharacterVisual>, Without<PlayerVisual>)>,
) {
    for (parent, mut loco) in &mut visuals {
        if let Ok(src) = bodies.get(parent.parent()) {
            loco.set_if_neq(*src);
        }
    }
}

/// A standing player's legacy name tag height above its avatar origin (m).
const TAG_LIFT: f32 = 1.05;
/// A standing character's head bone above its avatar origin (m): ~1.6 m above the feet.
const STANDING_HEAD: f32 = 1.6 - shared::movement::FLOAT_HEIGHT;

/// On a seated or mounted remote player's avatar: its head bone's height above the avatar origin.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct SeatedHead(pub f32);

/// A name's height above the avatar origin: `standing` on foot; seated or mounted (`head` = the
/// head bone above the origin), the same gap above the head as a standing player's.
pub fn tag_lift(standing: f32, head: Option<f32>) -> f32 {
    head.map_or(standing, |h| standing + h - STANDING_HEAD)
}

/// Tracks the head of every seated or mounted remote player (its rig's animated `Head` joint) and
/// moves its HL name plate to keep the standing gap above it.
fn seated_heads(
    mut commands: Commands,
    mut avatars: Query<(Entity, &RemoteAvatar, &Locomotion, &GlobalTransform, Option<&SeatedHead>, Option<&mut crate::hlui::world::HlWorldWidget>, Option<&Children>)>,
    players: Query<(), (With<PlayerName>, Without<Npc>, Without<Creature>)>,
    rigs: Query<&crate::appearance::AvatarVisual>,
    joints: Query<&GlobalTransform, Without<RemoteAvatar>>,
    mut logged: Local<std::collections::HashSet<Entity>>,
) {
    use shared::flight::MoveMode;
    for (av, a, loco, gt, seated, widget, kids) in &mut avatars {
        if !players.contains(a.data) {
            continue;
        }
        let rig_head = kids
            .into_iter()
            .flatten()
            .find_map(|c| rigs.get(*c).ok())
            .and_then(|v| v.bones.get("Head"))
            .and_then(|j| joints.get(*j).ok())
            .map(|j| j.translation().y - gt.translation().y);
        let sitting = loco.seated || matches!(loco.mode, MoveMode::Broom | MoveMode::MountGround | MoveMode::MountFly);
        if !sitting
            && let Some(h) = rig_head
            && loco.grounded
            && logged.insert(av)
        {
            info!("name tag: standing head {h:.2} m above the origin (assumed {STANDING_HEAD:.2})");
        }
        let head = rig_head.filter(|_| sitting);
        match (head, seated) {
            (Some(h), Some(s)) if (s.0 - h).abs() < 0.01 => {}
            (Some(h), s) => {
                if s.is_none() {
                    info!("name tag: seated head {h:.2} m above the origin (standing {STANDING_HEAD:.2}), plate at {:.2} m", tag_lift(crate::hlui::combat::PLATE_LIFT, Some(h)));
                }
                commands.entity(av).try_insert(SeatedHead(h));
            }
            (None, Some(_)) => {
                commands.entity(av).try_remove::<SeatedHead>();
            }
            (None, None) => {}
        }
        if let Some(mut w) = widget {
            let y = tag_lift(crate::hlui::combat::PLATE_LIFT, head);
            if (w.offset.y - y).abs() > 0.01 {
                w.offset.y = y;
            }
        }
    }
    logged.retain(|av| avatars.contains(*av));
}

fn name_tags(
    cam: Query<(&Camera, &GlobalTransform), With<OrbitCam>>,
    avatars: Query<(&GlobalTransform, Option<&SeatedHead>), With<RemoteAvatar>>,
    mut tags: Query<(&NameTag, &mut Node, &mut Visibility, &ComputedNode)>,
) {
    let Ok((camera, cam_tf)) = cam.single() else { return };
    for (tag, mut node, mut vis, computed) in &mut tags {
        let Ok((av, seated)) = avatars.get(tag.avatar) else { continue };
        let head = av.translation() + Vec3::Y * tag_lift(TAG_LIFT, seated.map(|s| s.0));
        let dist = head.distance(cam_tf.translation());
        let mut shown = false;
        if dist < 40.0
            && let Ok(p) = camera.world_to_viewport(cam_tf, head)
        {
            let w = computed.size().x * computed.inverse_scale_factor();
            node.left = px(p.x - w * 0.5);
            node.top = px(p.y - 18.0);
            shown = true;
        }
        let want = if shown { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

/// Online, the streaming debug overlay starts hidden (F5 still toggles it): it
/// covers the players the status line and name tags are about.
fn hide_stream_overlay(settings: Option<ResMut<crate::world::stream::StreamSettings>>) {
    if let Some(mut s) = settings {
        s.overlay = false;
    }
}

fn spawn_status_line(mut commands: Commands, existing: Query<(), With<StatusLine>>) {
    // Once per process (a re-armed session keeps the first; `status_line` is a `Single`).
    if !existing.is_empty() {
        return;
    }
    commands.spawn((
        StatusLine,
        Text::new("connecting..."),
        TextFont { font_size: 14.0.into(), ..default() },
        TextColor(Color::srgb(0.75, 0.95, 0.8)),
        Node { position_type: PositionType::Absolute, bottom: px(8), left: px(10), ..default() },
    ));
}

fn status_line(
    status: Res<NetStatus>,
    settings: Res<NetSettings>,
    npcs: Query<(), (With<Npc>, With<RemoteView>)>,
    creatures: Query<&Creature, With<RemoteView>>,
    mut text: Single<&mut Text, With<StatusLine>>,
) {
    let n = npcs.iter().count();
    let (enemies, wild) = creatures.iter().fold((0, 0), |(e, w), c| if c.hostile { (e + 1, w) } else { (e, w + 1) });
    let s = match (&status.joined_as, status.connected) {
        (Some(name), _) => format!(
            "ONLINE {} as {name} | {} other player(s){}{}{} nearby | rtt {:.0} ms",
            settings.args.server,
            status.remote_players.saturating_sub(n + enemies + wild),
            if n > 0 { format!(", {n} NPC(s)") } else { String::new() },
            if enemies > 0 { format!(", {enemies} enem{}", if enemies == 1 { "y" } else { "ies" }) } else { String::new() },
            if wild > 0 { format!(", {wild} animal(s)") } else { String::new() },
            status.rtt_ms
        ),
        (None, true) => format!("ONLINE {} | joining...", settings.args.server),
        (None, false) if status.started_at.is_some() => format!("connecting to {}...", settings.args.server),
        (None, false) => "loading world before connecting...".into(),
    };
    // rc160: a developer readout, hidden under HL's HUD (`OPENHL_DEBUG_HUD=1`: shown).
    let s = if crate::play::debug_hud() { s } else { String::new() };
    if text.0 != s {
        text.0 = s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc108: a seated or mounted player's name keeps the standing gap above its head.
    #[test]
    fn seated_tag_keeps_the_standing_gap_above_the_head() {
        assert_eq!(tag_lift(1.15, None), 1.15);
        assert!((tag_lift(1.15, Some(STANDING_HEAD)) - 1.15).abs() < 1e-6);
        let h = STANDING_HEAD - 0.4;
        assert!((tag_lift(1.15, Some(h)) - h - (1.15 - STANDING_HEAD)).abs() < 1e-6);
        assert!(tag_lift(TAG_LIFT, Some(h)) < TAG_LIFT);
    }

    #[test]
    fn seated_heads_initialises_in_a_world() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(seated_heads);
        s.initialize(&mut world);
        let _ = s.run((), &mut world);
    }
}
