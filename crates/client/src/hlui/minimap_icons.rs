//! U02: HL's map icons on the HUD minimap (`UI_BP_MiniMap`'s `mapHolder`), forward-up like the
//! view under them (`hud::minimap`): Floo flames (HL's seal when discovered, the undiscovered
//! fireplace otherwise), today's class objectives (`UI_T_ActiveMission` /
//! `UI_T_MAP_Assignment_Mission`), other players (`UI_T_PlayerLocation`) and the nearby map POIs
//! from HL's game DB (`mapdata`: dungeons, hamlets, dens, camps, shops...). Icons outside HL's
//! round window are hidden; objectives and the nearest Floo flame pin to the rim instead (HL's minimap
//! keeps quest markers on its edge). Updated at 10 Hz from a pool of image nodes.

use bevy::prelude::*;

use super::HlUi;
use super::mapdata::{IconKind, MapData};
use crate::camera::LocalPlayer;

const ICON_SEAL: &str = "/Game/UI/Icons/Map/UI_T_FastTravelSealFront";
const ICON_FLOO_OFF: &str = "/Game/UI/Icons/Map/UI_T_Fireplaces_Undiscovered";
const ICON_OTHER: &str = "/Game/UI/Icons/Map/UI_T_PlayerLocation";
/// Study group mates' tint (HL's UI gold).
const MATE_TINT: Color = Color::srgb(1.0, 0.82, 0.35);
/// Icon size as a fraction of the window.
const SIZE: f32 = 0.085;
/// How far from the window's centre an icon's centre may sit: the whole icon stays inside HL's
/// trim ring (`hud::MINIMAP_EDGE`). At the ring itself (the old 0.42) half of a pinned objective
/// hung outside the frame (ui-12's white icon at the lower left).
const RIM: f32 = super::hud::MINIMAP_EDGE - SIZE * 0.5 - 0.01;
const HZ: f32 = 10.0;

#[derive(Resource, Default)]
pub struct MinimapIcons {
    pool: Vec<Entity>,
    holder: Option<Entity>,
    next: f32,
}

pub fn register(app: &mut App) {
    app.init_resource::<MinimapIcons>().add_systems(Update, update.in_set(crate::net::NetSet));
}

/// Where a UE-space point lands in the minimap window (0..1, 0.5 = the player), forward up.
/// The inverse of `minimap.wgsl` with the window spanning `span` map-uv.
pub fn project(center: Vec2, fwd: Vec2, span: f32, p: Vec2) -> Vec2 {
    let delta = (super::map::ue_to_map(p) - center) / span;
    let right = Vec2::new(-fwd.y, fwd.x);
    Vec2::new(0.5 + delta.dot(right), 0.5 - delta.dot(fwd))
}

/// Pins a window position to the rim if it is outside it (Some), else keeps it; `None` when
/// outside and not pinned.
fn clamp_rim(p: Vec2, pin: bool) -> Option<Vec2> {
    let d = p - Vec2::splat(0.5);
    let l = d.length();
    if l <= RIM {
        Some(p)
    } else if pin {
        Some(Vec2::splat(0.5) + d / l * RIM)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn update(
    mut commands: Commands,
    mut st: ResMut<MinimapIcons>,
    hud: Res<super::hud::HlHud>,
    mut ui: ResMut<HlUi>,
    data: Res<MapData>,
    time: Res<Time<Real>>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    cam: Query<&crate::camera::OrbitCam>,
    others: Query<(&GlobalTransform, &crate::net::avatar::RemoteAvatar)>,
    nonplayers: Query<(), Or<(With<shared::net::Npc>, With<shared::enemy::Creature>)>>,
    ctx: (Option<Res<crate::world::stream::WorldStream>>, Option<Res<crate::dungeons::travel::CurrentWorld>>, Option<Res<crate::floo::FlooPoints>>, Option<Res<crate::floo::discovery::Discovery>>, Option<Res<crate::school::SchoolView>>, Option<Res<crate::daynight::GameTime>>),
    mut nodes: Query<(&mut Node, &mut ImageNode, &mut Visibility)>,
    (names, groups): (Query<&shared::net::PlayerName>, Option<Res<super::groups::GroupsView>>),
    (pins, theme): (Option<Res<super::questhud::QuestPins>>, Option<Res<crate::ui_theme::UiTheme>>),
) {
    let (ws, world, points, discovery, school, game) = ctx;
    let holder = hud.instance().and_then(|(_, i, _)| i.get("MiniMap/mapHolder"));
    if holder != st.holder {
        // A rebuilt HUD took the old pool with it.
        st.pool.clear();
        st.holder = holder;
    }
    let Some(holder) = holder else { return };
    let now = time.elapsed_secs();
    if now < st.next {
        return;
    }
    st.next = now + 1.0 / HZ;
    let overland = world.as_deref().is_none_or(|w| *w == crate::dungeons::travel::CurrentWorld::Overland);
    let mut want: Vec<(Vec2, &str, Color)> = vec![];
    // rc161: the tracked objective, pinned to the rim in HL's gold like its screen marker; drawn last (on top).
    let mut tracked: Vec<(Vec2, &str, Color)> = vec![];
    if overland
        && let (Ok(me), Ok(cam)) = (me.single(), cam.single())
    {
        let o = super::map::origin(&ws);
        let center = super::map::ue_to_map(super::map::bevy_to_ue(me.translation(), o));
        let fwd = Vec2::new(-cam.yaw.sin(), -cam.yaw.cos());
        let span = super::hud::MINIMAP_SPAN;
        let at = |p: Vec2, pin: bool| clamp_rim(project(center, fwd, span, p), pin);
        // POIs (nearest first so the pool's cap drops far ones).
        for i in data.icons.iter().filter(|i| i.kind.is_some_and(|k| k != IconKind::AncientMagic)) {
            if let Some(p) = at(i.ue, false) {
                want.push((p, i.icon.as_str(), Color::WHITE));
            }
        }
        if let Some(points) = points.as_deref() {
            // The nearest flame stays on the rim when off the map window (owner's playtest:
            // "I couldn't find a Floo place").
            let nearest = nearest_flame(&points.0, me.translation());
            for (i, f) in points.0.iter().enumerate() {
                let found = discovery.as_deref().is_some_and(|d| d.points.contains(&f.name));
                if let Some(p) = at(super::map::bevy_to_ue(f.pos, o), nearest == Some(i)) {
                    want.push((p, if found { ICON_SEAL } else { ICON_FLOO_OFF }, Color::WHITE));
                }
            }
        }
        // Social pass: study group mates in HL gold, kept on the rim when out of the window.
        let mates: Vec<&str> = groups.as_deref().map(|g| g.mates(None).map(|m| m.name.as_str()).collect()).unwrap_or_default();
        for (gt, a) in others.iter().filter(|(_, a)| !nonplayers.contains(a.data)) {
            let mate = names.get(a.data).is_ok_and(|n| mates.contains(&n.0.as_str()));
            if let Some(p) = at(super::map::bevy_to_ue(gt.translation(), o), mate) {
                want.push((p, ICON_OTHER, if mate { MATE_TINT } else { Color::WHITE }));
            }
        }
        if let Some(sync) = school.as_deref().and_then(|s| s.sync.as_ref()) {
            for ob in super::mapdata::class_objectives(sync, game.as_deref(), &data) {
                if let Some(p) = at(ob.ue.truncate(), true) {
                    want.push((p, if ob.active { super::map::ICON_ACTIVE } else { super::map::ICON_ASSIGNMENT }, Color::WHITE));
                }
            }
        }
        if super::questhud::tracked_marker() {
            let gold = theme.as_deref().map_or(Color::WHITE, super::questhud::tracked_tint);
            for (_, _, pos) in pins.as_deref().map_or(&[][..], |p| &p.0[..]) {
                if let Some(p) = at(super::map::bevy_to_ue(*pos, o), true) {
                    tracked.push((p, super::map::ICON_ACTIVE, gold));
                }
            }
        }
    }
    want.truncate(48 - tracked.len().min(48));
    want.extend(tracked);
    let paths: Vec<&str> = want.iter().map(|w| w.1).collect();
    ui.request_images(paths.iter().copied());
    let mut used = 0;
    for (p, path, tint) in want {
        let Some((img, _)) = ui.image(path) else { continue };
        let node = Node { position_type: PositionType::Absolute, left: percent((p.x - SIZE * 0.5) * 100.0), top: percent((p.y - SIZE * 0.5) * 100.0), width: percent(SIZE * 100.0), height: percent(SIZE * 100.0), ..default() };
        if used == st.pool.len() {
            let e = commands.spawn((Name::new("HL minimap icon"), node, ImageNode { color: tint, ..ImageNode::new(img) }, ZIndex(4), ChildOf(holder))).id();
            st.pool.push(e);
        } else if let Ok((mut n, mut i, mut v)) = nodes.get_mut(st.pool[used]) {
            // Main-thread pass: only real changes (an identical rewrite dirtied UI layout).
            n.set_if_neq(node);
            if i.image != img {
                i.image = img;
            }
            if i.color != tint {
                i.color = tint;
            }
            v.set_if_neq(Visibility::Inherited);
        }
        used += 1;
    }
    for e in st.pool.iter().skip(used) {
        if let Ok((_, _, mut v)) = nodes.get_mut(*e) {
            v.set_if_neq(Visibility::Hidden);
        }
    }
}

/// Floo Flames farther than this aren't pinned to the minimap's rim (m).
const PIN_FLAME_M: f32 = 400.0;

/// The index of the Floo Flame nearest `me` within [`PIN_FLAME_M`].
fn nearest_flame(points: &[crate::floo::data::FlooPoint], me: Vec3) -> Option<usize> {
    points.iter().enumerate().map(|(i, p)| (i, p.pos.distance(me))).filter(|(_, d)| *d <= PIN_FLAME_M).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems(update);
        s.initialize(&mut world).unwrap();
    }

    #[test]
    fn nearest_flame_is_pinned() {
        let pt = |x: f32| crate::floo::data::FlooPoint { name: format!("p{x}"), world_name: String::new(), pos: Vec3::new(x, 0.0, 0.0), yaw: 0.0, is_floo: false };
        let points = vec![pt(300.0), pt(-150.0), pt(900.0)];
        assert_eq!(nearest_flame(&points, Vec3::ZERO), Some(1));
        assert_eq!(nearest_flame(&points, Vec3::new(2000.0, 0.0, 0.0)), None, "nothing within reach: no pin");
    }

    #[test]
    fn projection_is_forward_up() {
        let c = super::super::map::ue_to_map(Vec2::ZERO);
        // Looking along +X in map uv (fwd = (1, 0)): a point ahead is above the centre.
        let ahead = Vec2::new(10_000.0, 0.0);
        let p = project(c, Vec2::X, 0.03, ahead);
        assert!(p.y < 0.5 && (p.x - 0.5).abs() < 1e-4, "{p:?}");
        assert_eq!(clamp_rim(Vec2::new(2.0, 0.5), false), None);
        let pinned = clamp_rim(Vec2::new(2.0, 0.5), true).unwrap();
        assert!((pinned.x - (0.5 + RIM)).abs() < 1e-5);
        // A pinned icon's far edge stays inside the trim ring.
        assert!(pinned.x + SIZE * 0.5 - 0.5 <= super::super::hud::MINIMAP_EDGE);
    }
}
