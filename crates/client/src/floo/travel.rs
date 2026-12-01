//! Floo travel, client half (docs/design/floo-map.md): watches the replicated [`FlooFx`] edges
//! on every player — local and remote alike — and plays the departure/arrival green flame +
//! sound at that entity's *current* position (departing: still at the origin, since the server
//! hasn't moved it yet; arriving: already at the destination, same tick the position replicates
//! — see `server::floo`'s module doc). On the local player's own edges it also raises/lowers the
//! HL-style loading overlay and snaps the camera to the destination's facing (`ZRot` is a
//! Rotator the server can set on the body, but the camera yaw that actually decides where the
//! player looks — and what `PlayerInput::yaw` sends next tick — is client-owned input).
//!
//! Sending the request lives here too: the map screen only writes [`FlooTravelRequest`].

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use avian3d::prelude::*;
use bevy::prelude::*;
use lightyear::prelude::MessageSender;
use shared::net::{FlooFx, FlooRequest, ReliableChannel};

use crate::{
    anim::{AnimOverlay, AnimSet},
    camera::{LocalPlayer, OrbitCam},
    net::avatar::RemoteAvatar,
    objects::vfx::{LayerKind, LayerSpec, MatSpec, ParticleParams, VfxEmitter},
    sfx::{SfxEvent, SfxTarget, rules},
    ui_theme::{FontRole, UiTheme, spawn_spinner},
};

/// Written by the map screen when the player confirms a travel; turned into a [`FlooRequest`]
/// to the server.
#[derive(Message, Clone, Debug)]
pub struct FlooTravelRequest(pub String);

/// HL's Floo green (close to `VFX_NS_Floo_Fire` / `VFX_NS_Floo_Flash`'s look).
const FLOO_COLOR: Vec3 = Vec3::new(0.15, 1.0, 0.35);

#[derive(Resource)]
pub struct FlooFxAssets {
    sphere: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
}

pub fn setup_assets(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>, mut materials: ResMut<Assets<StandardMaterial>>) {
    commands.insert_resource(FlooFxAssets {
        sphere: meshes.add(Sphere::new(1.0).mesh().ico(3).expect("ico sphere")),
        mat: materials.add(StandardMaterial {
            base_color: Color::linear_rgba(FLOO_COLOR.x, FLOO_COLOR.y, FLOO_COLOR.z, 1.0),
            emissive: LinearRgba::rgb(FLOO_COLOR.x * 1200.0, FLOO_COLOR.y * 1200.0, FLOO_COLOR.z * 1200.0),
            unlit: true,
            ..default()
        }),
    });
}

fn flame_layer(key: &str, kind: LayerKind, count: u32, life: f32, size: f32, spread: f32, rise: f32) -> LayerSpec {
    let c = FLOO_COLOR.extend(1.0);
    LayerSpec {
        kind,
        mat: MatSpec {
            key: format!("floo_{key}"),
            texture: None,
            file: None,
            params: ParticleParams {
                channel: Vec4::X,
                remap_min: c * 8.0,
                remap_max: c * 40.0,
                // Procedural glow (x = 2), remap exponent 1, gain 1 (same recipe as net/spellfx.rs).
                misc: Vec4::new(2.0, 1.0, 1.0, 0.0),
                exposure: Vec4::new(crate::world::light_units::EXPOSURE_GAIN, 1.0 / (1.2 * 2f32.powf(7.0)), 0.0, 0.0),
            },
        },
        grid: UVec2::ONE,
        pivot_v: 0.5,
        size: Vec2::splat(size),
        count,
        life,
        rise,
        spread,
        color: Vec4::ONE,
    }
}

/// A green flame burst (core + particles + light) at `pos`, for [`watch_fx`] on every departure
/// / arrival edge.
fn spawn_flame(commands: &mut Commands, assets: &FlooFxAssets, pos: Vec3) {
    commands.spawn((
        Name::new("Floo flame"),
        Transform::from_translation(pos),
        Visibility::default(),
        PointLight { color: Color::linear_rgb(FLOO_COLOR.x, FLOO_COLOR.y, FLOO_COLOR.z), intensity: 500_000.0, range: 8.0, shadow_maps_enabled: false, ..default() },
        crate::net::spellfx::FxLife::new(0.9, 0.55, 500_000.0),
        children![
            (Mesh3d(assets.sphere.clone()), MeshMaterial3d(assets.mat.clone()), Transform::from_scale(Vec3::splat(0.2)), bevy::light::NotShadowCaster),
            (
                Transform::default(),
                Visibility::default(),
                VfxEmitter {
                    family: "floo".into(),
                    seed: (pos.x * 3.7 + pos.z * 5.3).fract().abs(),
                    layers: vec![
                        flame_layer("flame", LayerKind::Flame, 5, 0.8, 0.3, 0.25, 0.9),
                        flame_layer("embers", LayerKind::Embers, 16, 1.0, 0.03, 0.4, 1.1),
                        flame_layer("twinkle", LayerKind::Twinkle, 10, 0.5, 0.05, 0.3, 0.2),
                    ],
                },
            ),
        ],
    ));
}

/// `OPENHL_FLOO_GLOW`: `0` = no idle glow; `old` = the 2026-10-12 glow (a 60 000 lm, 5 m light
/// 0.3 m above the point). Default: the light sits at the flame's height at a lantern's strength
/// (800 lm, 4 m), see [`spawn_hearth_glow`].
fn glow_mode() -> u8 {
    static V: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *V.get_or_init(|| match std::env::var("OPENHL_FLOO_GLOW").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Ok("0") | Ok("off") => 0,
        Ok("old") => 1,
        _ => 2,
    })
}

/// The idle glow is on (`OPENHL_FLOO_GLOW` not `0`).
pub fn glow_enabled() -> bool {
    glow_mode() != 0
}

/// The idle Floo glow on a nearby fireplace (owner's playtest, 2026-10-12: Floo Flames "should
/// be highlighted"): the same green flame recipe as [`spawn_flame`], quieter and looping (the
/// particles are stateless, so an emitter that stays alive keeps burning), plus a soft green
/// light. `floo::prompt::glow` keeps one on the nearest flame in range.
///
/// HL's Floo Flames (`FastTravelLocations`) are not all in fireplaces: `FT_HW_FlyingClass` burns
/// on the open lawn under the castle wall, where OpenHL places no brazier. The RC54b/RC55 rain
/// gate captures (camera at the owner's wall spot, 11 m from it) showed it as a hard-edged green
/// disc on the grass: a 60 000 lm light 0.3 m above flat ground is still ~190 lux at its 5 m
/// range cutoff, and 12 000 lm 1 m up still painted a saturated 6 m pool under the night exposure.
/// HL's placed lanterns and candles around that wall convert to a few hundred lumens, so the light
/// now sits 1 m up, at the flame, at 800 lm over 4 m (a bright lantern: ~40 lux under it, 2.5 lux
/// at the cutoff), a glow around the flame in a hearth and on a lawn alike.
pub fn spawn_hearth_glow(commands: &mut Commands, pos: Vec3) -> Entity {
    let (light_y, intensity, range) = if glow_mode() == 1 { (0.0, 60_000.0, 5.0) } else { (1.0, 800.0, 4.0) };
    commands
        .spawn((
            Name::new("Floo hearth glow"),
            Transform::from_translation(pos),
            Visibility::default(),
            children![
                (
                    Transform::from_xyz(0.0, light_y, 0.0),
                    Visibility::default(),
                    PointLight { color: Color::linear_rgb(FLOO_COLOR.x, FLOO_COLOR.y, FLOO_COLOR.z), intensity, range, shadow_maps_enabled: false, ..default() },
                ),
                (
                Transform::default(),
                Visibility::default(),
                VfxEmitter {
                    family: "floo".into(),
                    seed: (pos.x * 2.9 + pos.z * 4.1).fract().abs(),
                    layers: vec![flame_layer("hearth", LayerKind::Flame, 3, 1.2, 0.22, 0.3, 0.5), flame_layer("hearth_embers", LayerKind::Embers, 8, 1.6, 0.025, 0.35, 0.8)],
                },
                )
            ],
        ))
        .id()
}

/// The idle glow where HL's own Floo flame burns (`floo::prompt::glow`): only the soft green light
/// of [`spawn_hearth_glow`], on the flame; HL's system draws the flame itself.
pub fn spawn_flame_light(commands: &mut Commands, flame: Vec3) -> Entity {
    let (intensity, range) = if glow_mode() == 1 { (60_000.0, 5.0) } else { (800.0, 4.0) };
    commands
        .spawn((
            Name::new("Floo hearth glow"),
            Transform::from_translation(flame),
            Visibility::default(),
            PointLight { color: Color::linear_rgb(FLOO_COLOR.x, FLOO_COLOR.y, FLOO_COLOR.z), intensity, range, shadow_maps_enabled: false, ..default() },
        ))
        .id()
}

/// Plays `name` as `anim`'s overlay (inserting [`AnimOverlay`] if it doesn't have one yet) — a
/// free function rather than a closure over `commands`/`overlays` so [`watch_fx`] can still use
/// both of them again right after calling this (a closure borrowing `commands` would hold that
/// borrow for as long as the closure lives).
fn play_overlay(commands: &mut Commands, overlays: &mut Query<&mut AnimOverlay>, anim: Option<Entity>, name: &str) {
    let Some(t) = anim else { return };
    match overlays.get_mut(t) {
        Ok(mut o) => o.play = Some(name.to_owned()),
        Err(_) => {
            commands.entity(t).insert(AnimOverlay { play: Some(name.to_owned()), hold: None });
        }
    }
}

/// Whether the loading overlay is up, and — once the player has arrived — whether it's still
/// waiting for the destination's collision before fading out (`map_ui.rs` reads `active`).
///
/// **Delegated (2026-10-02):** the shared transition pipeline (`crate::transit`,
/// docs/design/transitions.md) now covers, prefetches, holds and reveals every jump, Floo's
/// included, off the replicated `shared::net::Transit`. This resource only carries the
/// destination's `label` to that curtain (and `active` for `map_ui` / `dungeons::travel`); its
/// own full-screen overlay stands down while the curtain owns the screen.
#[derive(Resource, Default)]
pub struct TravelOverlay {
    pub active: bool,
    pub label: String,
    awaiting_ground: bool,
    since: f32,
}

/// The point name just sent to the server (so the overlay can name the destination even though
/// the server only echoes it back via the position jump, not a dedicated message).
#[derive(Resource, Default)]
pub struct PendingFloo(pub Option<String>);

/// The map screen asked to travel: sends the request and remembers the name for the overlay.
pub fn send_requests(
    mut events: MessageReader<FlooTravelRequest>,
    mut pending: ResMut<PendingFloo>,
    mut links: Query<&mut MessageSender<FlooRequest>, With<crate::net::NetClient>>,
) {
    for FlooTravelRequest(name) in events.read() {
        pending.0 = Some(name.clone());
        for mut tx in &mut links {
            tx.send::<ReliableChannel>(FlooRequest(name.clone()));
        }
    }
}

/// Every departure/arrival edge (local or remote, and population/schedule NPCs once the
/// `server::floo::start_npc_travel` hook is wired up: this only keys off [`FlooFx`], never
/// `ServerPlayer`) plays the flame + sound where that entity currently is, and the anim overlay
/// (`floo_enter` -> `floo_idle` while held, `floo_exit` on arrival) on its body — the local
/// player's own edges also drive the loading overlay and the camera facing.
pub fn watch_fx(
    mut commands: Commands,
    assets: Option<Res<FlooFxAssets>>,
    mut last: Local<HashMap<Entity, FlooFx>>,
    q: Query<(Entity, &FlooFx, &GlobalTransform, Option<&LocalPlayer>)>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    mut sfx: MessageWriter<SfxEvent>,
    mut overlay: ResMut<TravelOverlay>,
    mut pending: ResMut<PendingFloo>,
    mut cam: Query<&mut OrbitCam>,
) {
    let Some(assets) = assets else { return };
    for (e, fx, gt, local) in &q {
        let prev = last.get(&e).copied().unwrap_or_default();
        let pos = gt.translation();
        // Same "data entity vs. rendered body" split `gathering::ui::drink_cues` uses: the local
        // player's body *is* its data entity, a remote player's is found through `RemoteAvatar`;
        // an entity that renders itself directly (e.g. an NPC) falls back to its own descendants.
        let body = if local.is_some() { Some(e) } else { avatars.iter().find(|(_, a)| a.data == e).map(|(av, _)| av).or(Some(e)) };
        let anim = body.and_then(|b| std::iter::once(b).chain(children.iter_descendants(b)).find(|d| sets.contains(*d)));
        if fx.departing != prev.departing {
            spawn_flame(&mut commands, &assets, pos);
            sfx.write(SfxEvent::at(rules::FLOO_DEPART_BANK, SfxTarget::FirstEvent, pos));
            play_overlay(&mut commands, &mut overlays, anim, "floo_enter");
            if local.is_some() {
                overlay.active = true;
                overlay.awaiting_ground = false;
                overlay.label = pending.0.take().map_or_else(|| "a Floo point".into(), |n| super::map_ui::display_name(&n));
            }
        }
        if fx.arriving != prev.arriving {
            spawn_flame(&mut commands, &assets, pos);
            sfx.write(SfxEvent::at(rules::FLOO_ARRIVE_BANK, SfxTarget::FirstEvent, pos));
            play_overlay(&mut commands, &mut overlays, anim, "floo_exit");
            if local.is_some() {
                if let Ok(mut orbit) = cam.single_mut() {
                    // The body's own `Rotation` (set by the server) already faces `ZRot`; drive
                    // the camera (and so the next `PlayerInput::yaw`) to match it, same convention
                    // (`shared::movement`: 0 = facing -Z, positive turns left).
                    let fwd = gt.forward();
                    orbit.yaw = f32::atan2(-fwd.x, -fwd.z);
                }
                overlay.awaiting_ground = true;
                overlay.since = 0.0;
            }
        }
        last.insert(e, *fx);
    }
}

/// While waiting for the local player's new spot to have ground under it (or 5 s pass), keeps
/// the loading overlay up so the destination never pops in on screen.
pub fn poll_arrival(time: Res<Time>, spatial: SpatialQuery, player: Query<&GlobalTransform, With<LocalPlayer>>, mut overlay: ResMut<TravelOverlay>) {
    if !overlay.awaiting_ground {
        return;
    }
    overlay.since += time.delta_secs();
    let Ok(gt) = player.single() else { return };
    let probe = gt.translation() + Vec3::Y * 2.0;
    let ready = spatial.cast_ray(probe, Dir3::NEG_Y, 12.0, true, &SpatialQueryFilter::default()).is_some();
    if ready || overlay.since > 5.0 {
        overlay.active = false;
        overlay.awaiting_ground = false;
    }
}

// ---------------------------------------------------------------------------
// Loading overlay UI (HL's own loading art + spinner, `ui_theme`)
// ---------------------------------------------------------------------------

#[derive(Component)]
pub(super) struct OverlayRoot;
#[derive(Component)]
pub(super) struct OverlayLabel;

/// Built once, hidden; shown/updated by [`update_overlay_ui`] off [`TravelOverlay`].
pub fn build_overlay(mut commands: Commands) {
    commands
        .spawn((
            OverlayRoot,
            Node {
                position_type: PositionType::Absolute,
                left: px(0),
                top: px(0),
                right: px(0),
                bottom: px(0),
                display: Display::None,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                flex_direction: FlexDirection::Column,
                row_gap: px(16),
                ..default()
            },
            BackgroundColor(Color::BLACK),
            GlobalZIndex(900),
        ))
        .with_children(|root| {
            root.spawn((Text::new("Travelling by Floo..."), OverlayLabel));
        });
}

/// Shows HL's loading art behind the spinner + label once the theme is ready (same "settles
/// late" posture as every other screen `ui_theme` draws).
pub(super) fn update_overlay_ui(
    mut commands: Commands,
    overlay: Res<TravelOverlay>,
    transit: Option<Res<crate::transit::TransitView>>,
    theme: Res<UiTheme>,
    mut dressed: Local<bool>,
    root: Query<Entity, With<OverlayRoot>>,
    mut node: Query<&mut Node, With<OverlayRoot>>,
    mut label: Query<(&mut Text, &mut TextFont, &mut TextColor), With<OverlayLabel>>,
) {
    let Ok(root) = root.single() else { return };
    if theme.settled() && !*dressed {
        *dressed = true;
        if let Some(img) = theme.image("loading_art") {
            commands.entity(root).insert(ImageNode { image_mode: NodeImageMode::Stretch, ..ImageNode::new(img) });
        }
        spawn_spinner(&mut commands, root, &theme, 64.0);
    }
    // The shared transition curtain (`crate::transit`) covers every jump, Floo's included.
    let curtain = transit.is_some_and(|t| t.owns_screen());
    // Main-thread pass (2026-10-31): write only real changes; an identical rewrite every frame
    // dirtied UI layout (`hlui::layout_gate`) and text measurement.
    if let Ok(mut n) = node.single_mut() {
        let want = if overlay.active && !curtain { Display::Flex } else { Display::None };
        if n.display != want {
            n.display = want;
        }
    }
    if let Ok((mut text, mut font, mut color)) = label.single_mut() {
        let want = format!("Travelling to {}...", overlay.label);
        if **text != want {
            **text = want;
        }
        let f = theme.font(FontRole::Header);
        if font.font != f {
            font.font = f;
        }
        let size = 22.0.into();
        if font.font_size != size {
            font.font_size = size;
        }
        if color.0 != theme.gold {
            color.0 = theme.gold;
        }
    }
}
