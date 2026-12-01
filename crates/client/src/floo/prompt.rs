//! World-space interact prompt at a Floo Flame (owner's ask, 2026-10-02: "walking up to a Floo
//! Flame shows an interact prompt... opening the map in travel mode"). One lightweight anchor
//! entity per nearby point ([`FlooAnchor`], spawned once [`FlooPoints`] loads); each frame, the
//! nearest one within [`INTERACT_M`] of the local player gets HL's own `UI_BP_InteractButton`
//! (`hlui::world::HlWorldWidget`) when `hlui::enabled()`, else a plain text line (same fallback
//! posture as every other screen in this codebase). `E` opens the map screen already open from
//! anywhere (docs/design/floo-map.md "Departure rule": the map itself is always viewable; this
//! is just a fast path to it, and does nothing if no flame is in range — the actual gating lives
//! in `server::floo::receive_requests` and is previewed client-side by [`super::travel_reason`]).

use bevy::prelude::*;

use super::{FlooPoints, data::INTERACT_M, discovery::Discovery, map_ui::MapRoot, map_ui::MapState};
use crate::camera::{InputBlocked, LocalPlayer};

/// One Floo point's world position, for the proximity/prompt check only (the map screen itself
/// still reads [`FlooPoints`] directly).
#[derive(Component)]
struct FlooAnchor(String);

#[derive(Resource, Default)]
struct Spawned(bool);

/// Spawns one static anchor per loaded point, once (`FlooPoints` only grows at startup —
/// `floo::poll_load` sets it exactly once — so there's no streaming/culling to do here: HL's own
/// per-world point counts are small, under 90 total).
fn spawn_anchors(mut commands: Commands, points: Res<FlooPoints>, mut spawned: ResMut<Spawned>) {
    if spawned.0 || points.0.is_empty() {
        return;
    }
    spawned.0 = true;
    // The Room of Requirement's row (guidance pass) stands at the Room's door: no flame there.
    for p in points.0.iter().filter(|p| p.name != super::data::ROOM_POINT) {
        commands.spawn((FlooAnchor(p.name.clone()), Transform::from_translation(p.pos), GlobalTransform::default(), Visibility::Hidden, Name::new(format!("Floo anchor: {}", p.name))));
    }
}

/// The anchor currently in interact range, if any (nearest discovered one).
#[derive(Resource, Default)]
pub struct NearFlame(pub Option<(Entity, String)>);

#[derive(Component)]
struct PromptText;

fn build_prompt(mut commands: Commands) {
    commands.spawn((
        PromptText,
        Text::new(""),
        TextFont { font_size: 20.0.into(), ..default() },
        TextColor(Color::srgb(0.92, 0.92, 0.85)),
        Node { position_type: PositionType::Absolute, bottom: px(140), left: px(0), right: px(0), justify_self: JustifySelf::Center, ..default() },
        Visibility::Hidden,
    ));
}

/// Finds the nearest discovered anchor within [`INTERACT_M`] and keeps the HL/plain-text prompt
/// on it in sync (inserted/removed as the player walks in and out of range, same posture as
/// `school/ui.rs`'s spell-station prompts).
fn track(
    mut commands: Commands,
    discovery: Res<Discovery>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    anchors: Query<(Entity, &GlobalTransform, &FlooAnchor)>,
    mut near: ResMut<NearFlame>,
    mut text: Query<(&mut Text, &mut Visibility), With<PromptText>>,
) {
    let Ok(gt) = local.single() else { return };
    let feet = gt.translation();
    let best = anchors
        .iter()
        .filter(|(_, _, a)| discovery.is_discovered(&a.0))
        .map(|(e, at, a)| (e, a.0.clone(), at.translation().distance(feet)))
        .filter(|(.., d)| *d <= INTERACT_M)
        .min_by(|a, b| a.2.total_cmp(&b.2));
    let target = best.map(|(e, name, _)| (e, name));
    if near.0.as_ref().map(|(e, _)| *e) != target.as_ref().map(|(e, _)| *e) {
        if let Some((prev, _)) = &near.0 {
            commands.entity(*prev).remove::<crate::hlui::world::HlWorldWidget>();
        }
        if let Some((e, name)) = &target {
            if crate::hlui::enabled() {
                commands.entity(*e).insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 1.0).text("DisplayText", "Floo Travel"));
            } else if let Ok((mut t, mut vis)) = text.single_mut() {
                **t = format!("[E] Floo Travel ({})", super::map_ui::display_name(name));
                *vis = Visibility::Visible;
            }
        } else if let Ok((_, mut vis)) = text.single_mut() {
            *vis = Visibility::Hidden;
        }
        near.0 = target;
    }
}

/// `E` near a discovered flame opens the map (same display toggle `map_ui::toggle`'s `M` does);
/// does nothing if no flame is in range, or the screen is already open.
fn interact_key(keys: Res<ButtonInput<KeyCode>>, near: Res<NearFlame>, mut state: ResMut<MapState>, mut root: Query<&mut Node, With<MapRoot>>, mut blocked: ResMut<InputBlocked>) {
    if !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)) || near.0.is_none() || state.open {
        return;
    }
    state.open = true;
    if let Ok(mut node) = root.single_mut()
        && !crate::hlui::enabled()
    {
        node.display = Display::Flex;
    }
    blocked.0 = true;
}

/// A fireplace glows (HL's Floo green, [`super::travel::spawn_hearth_glow`]) while the player is
/// within this of it (m), discovered or not: it reads as a Floo Flame from across the room.
pub const GLOW_M: f32 = 12.0;

/// The glowing flame now: (point name, sits on HL's own flame, glow entity).
#[derive(Resource, Default)]
struct Glow(Option<(String, bool, Entity)>);

/// How far from a Floo point HL's own Floo flame may burn and still be that point's flame (m). The
/// point is the arrival spot on the floor; the flame burns in a bowl or hearth beside it.
pub const FLAME_SNAP_M: f32 = 4.0;

/// `OPENHL_FLOO_GLOW_SNAP=0`: the glow's homemade flame sits on the Floo point itself (the floor
/// arrival spot) even where HL's own Floo flame burns beside it (before rc162: the floating green
/// dot on the Great Hall floor).
fn snap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_FLOO_GLOW_SNAP").is_ok_and(|v| v.trim() == "0"))
}

/// An HL Floo flame system (`VFX_NS_Floo_Bowl_Flames_V2`, `VFX_NS_Floo_Fireplace_Flames_V2`).
fn is_floo_flame(path: &str) -> bool {
    path.contains("/FlooPowder/VFX_NS_Floo_")
}

/// HL's own Floo flame nearest `point` within [`FLAME_SNAP_M`], if one burns there.
pub fn flame_near(point: Vec3, flames: impl Iterator<Item = Vec3>) -> Option<Vec3> {
    flames.map(|f| (f, f.distance(point))).filter(|(_, d)| *d <= FLAME_SNAP_M).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(f, _)| f)
}

/// The Floo point nearest `feet` within [`GLOW_M`], if any.
pub fn glow_target(points: &[super::data::FlooPoint], feet: Vec3) -> Option<&super::data::FlooPoint> {
    points.iter().filter(|p| p.name != super::data::ROOM_POINT).map(|p| (p, p.pos.distance(feet))).filter(|(_, d)| *d <= GLOW_M).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(p, _)| p)
}

/// Keeps one hearth glow on the nearest Floo Flame in range (moved / removed as the player walks).
/// Where HL's own Floo flame burns beside the point (a wall bowl, a hearth), only a soft green light
/// sits on that flame: HL draws the flame itself, and the homemade one at the floor arrival spot
/// read as a floating green dot across the Great Hall (rc160 video). `OPENHL_FLOO_GLOW=0`: none.
fn glow(
    mut commands: Commands,
    points: Res<FlooPoints>,
    local: Query<&GlobalTransform, With<LocalPlayer>>,
    flames: Query<(&crate::objects::ambient_fx::AmbientNiagara, &GlobalTransform)>,
    mut glow: ResMut<Glow>,
) {
    let target = local.single().ok().filter(|_| super::travel::glow_enabled()).and_then(|gt| glow_target(&points.0, gt.translation() - Vec3::Y * shared::movement::FLOAT_HEIGHT));
    let flame = target.filter(|_| snap_enabled()).and_then(|p| flame_near(p.pos, flames.iter().filter(|(a, _)| is_floo_flame(a.path)).map(|(_, t)| t.translation())));
    if glow.0.as_ref().map(|g| (g.0.as_str(), g.1)) == target.map(|p| (p.name.as_str(), flame.is_some())) {
        return;
    }
    if let Some((_, _, e)) = glow.0.take()
        && let Ok(mut ec) = commands.get_entity(e)
    {
        ec.despawn();
    }
    if let Some(p) = target {
        let e = match flame {
            Some(f) => {
                info!("floo: hearth glow on {} at HL's flame ({:.1}, {:.1}, {:.1})", p.name, f.x, f.y, f.z);
                super::travel::spawn_flame_light(&mut commands, f)
            }
            None => {
                info!("floo: hearth glow on {} at ({:.1}, {:.1}, {:.1})", p.name, p.pos.x, p.pos.y, p.pos.z);
                super::travel::spawn_hearth_glow(&mut commands, p.pos + Vec3::Y * 0.3)
            }
        };
        glow.0 = Some((p.name.clone(), flame.is_some(), e));
    }
}

pub struct FlooPromptPlugin;

impl Plugin for FlooPromptPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Spawned>().init_resource::<NearFlame>().init_resource::<Glow>().add_systems(Startup, build_prompt).add_systems(Update, (spawn_anchors, track, interact_key, glow).chain().in_set(crate::net::NetSet));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((spawn_anchors, track, interact_key, glow).chain());
        s.initialize(&mut world).unwrap();
    }

    /// Owner's playtest: a nearby fireplace glows, known or not; the nearest one wins.
    #[test]
    fn nearest_flame_in_range_glows() {
        let pt = |name: &str, x: f32| super::super::data::FlooPoint { name: name.into(), world_name: "Hogwarts".into(), pos: Vec3::new(x, 0.0, 0.0), yaw: 0.0, is_floo: false };
        let points = vec![pt("A", 10.0), pt("B", -4.0), pt("C", 40.0)];
        assert_eq!(glow_target(&points, Vec3::ZERO).map(|p| p.name.as_str()), Some("B"));
        assert_eq!(glow_target(&points, Vec3::new(38.0, 0.0, 0.0)).map(|p| p.name.as_str()), Some("C"));
        assert!(glow_target(&points, Vec3::new(25.0, 0.0, 0.0)).is_none(), "nothing within GLOW_M");
    }

    /// rc162: the glow sits on HL's own Floo flame beside the floor arrival point, never on the
    /// floor itself when that flame burns there; other fires don't count.
    #[test]
    fn glow_snaps_to_hl_floo_flame() {
        let point = Vec3::new(0.0, 0.0, 0.0);
        let bowl = Vec3::new(1.5, 1.6, -0.8);
        assert_eq!(flame_near(point, [Vec3::new(9.0, 1.0, 0.0), bowl].into_iter()), Some(bowl));
        assert_eq!(flame_near(point, [Vec3::new(5.0, 1.0, 0.0)].into_iter()), None, "beyond FLAME_SNAP_M");
        assert!(is_floo_flame("/Game/VFX/Particles/Magic/FlooPowder/VFX_NS_Floo_Bowl_Flames_V2"));
        assert!(is_floo_flame("/Game/VFX/Particles/Magic/FlooPowder/VFX_NS_Floo_Fireplace_Flames_V2"));
        assert!(!is_floo_flame("/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Torch_Med"));
    }
}
