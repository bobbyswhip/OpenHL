//! Entrance/exit markers (docs/design/dungeons.md): a beacon per Overland entrance (HL's own
//! `BeaconXPos/Y/Z`), raised as HL does only while tracked or near (`dungeons.beacon_mode`), plus one
//! exit marker inside the active dungeon, a "Press E" prompt in reach, and turning E into a
//! [`DungeonEnterInput`] (`travel::send_requests` turns that into the network message).

use bevy::{light::NotShadowCaster, prelude::*};

use super::{DungeonMarkers, data, travel::CurrentWorld};
use crate::camera::{InputBlocked, LocalPlayer};

/// A spawned marker: `name` is what goes over the wire (a real `DungeonEntrances.DungeonName`
/// for an Overland entrance, [`data::EXIT_TOKEN`] for the one inside a dungeon).
#[derive(Component)]
pub struct Marker {
    pub name: String,
}

/// Tags every Overland entrance marker (so they can all be despawned while inside a dungeon —
/// there is nothing in there to walk back up to).
#[derive(Component)]
pub(crate) struct OverlandMarker;

#[derive(Component)]
pub(crate) struct ExitMarker;

#[derive(Resource)]
pub(crate) struct MarkerAssets {
    mesh: Handle<Mesh>,
    enter: Handle<StandardMaterial>,
    exit: Handle<StandardMaterial>,
}

pub fn setup_assets(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>, mut materials: ResMut<Assets<StandardMaterial>>) {
    let glow = |c: Vec3| StandardMaterial { base_color: Color::linear_rgba(c.x, c.y, c.z, 0.35), emissive: LinearRgba::rgb(c.x * 4.0, c.y * 4.0, c.z * 4.0), alpha_mode: AlphaMode::Add, unlit: true, cull_mode: None, ..default() };
    commands.insert_resource(MarkerAssets {
        mesh: meshes.add(Cylinder::new(0.3, 2.6)),
        // Violet for an entrance (HL's dungeon beacon colour), green for the way out.
        enter: materials.add(glow(Vec3::new(0.55, 0.25, 1.0))),
        exit: materials.add(glow(Vec3::new(0.2, 1.0, 0.5))),
    });
}

/// R26: the glowing cylinder is homemade art, so it starts hidden; HL's beacon (`hl_beacons`)
/// is the only visual. `OPENHL_SPELL_PLACEHOLDER=1` shows it until the beacon plays, as before.
fn cylinder_visibility() -> Visibility {
    if crate::net::spellfx::placeholders_enabled() { Visibility::default() } else { Visibility::Hidden }
}

/// Spawns one beacon per Overland entrance door once the marker data has loaded, and clears them
/// while a dungeon is active (resets so they come back when the player returns).
pub fn rebuild_overland_markers(
    mut commands: Commands,
    assets: Option<Res<MarkerAssets>>,
    markers: Res<DungeonMarkers>,
    current: Res<CurrentWorld>,
    mut spawned: Local<bool>,
    mut sealed_for: Local<Vec<String>>,
    existing: Query<Entity, With<OverlandMarker>>,
) {
    let Some(assets) = assets else { return };
    // `dungeons.disabled` (replicated): a change respawns the beacons without the sealed ones.
    let sealed = shared::net::dungeon_tuning::DISABLED.get();
    let resync = *sealed_for != sealed;
    if !matches!(*current, CurrentWorld::Overland) || resync {
        if *spawned {
            for e in &existing {
                commands.entity(e).despawn();
            }
            *spawned = false;
        }
        *sealed_for = sealed;
        if !matches!(*current, CurrentWorld::Overland) {
            return;
        }
    }
    if *spawned || markers.0.is_empty() {
        return;
    }
    *spawned = true;
    let ents = open_entrances(&markers.0);
    for m in &ents {
        commands.spawn((
            Marker { name: m.dungeon_name.clone() },
            OverlandMarker,
            Mesh3d(assets.mesh.clone()),
            MeshMaterial3d(assets.enter.clone()),
            Transform::from_translation(m.pos + Vec3::Y * 1.3),
            cylinder_visibility(),
            NotShadowCaster,
        ));
    }
    info!("dungeons: {} entrance marker(s) placed in the Overland", ents.len());
}

/// The entrances that get a beacon: one per world, none for a sealed one (`dungeons.disabled`).
pub(crate) fn open_entrances(markers: &[data::DungeonMarker]) -> Vec<&data::DungeonMarker> {
    data::entrance_markers(markers).into_iter().filter(|m| !shared::net::dungeon_sealed(&m.world_key, &m.dungeon_name)).collect()
}

/// How many frames to wait for a dungeon's own door objects to stream in before giving up and
/// placing the exit marker at the stand-in spot anyway (docs/design/dungeons.md "Next") — about
/// 3 s at 60 fps, generous next to `Cav_Dungeon_03`'s own measured object/collider build times.
const DOOR_WAIT_FRAMES: u32 = 180;

/// Inside a dungeon: one exit marker at its real door, the `"door"`-family object nearest the
/// local origin (every separate world's own frame — docs/design/dungeons.md §1), found among the
/// objects this session has already spawned (`crate::objects`'s generic pipeline, which renders a
/// dungeon's doors/chests for free — see that doc's §4). Falls back to a fixed offset from
/// where we landed if no door object streams in within [`DOOR_WAIT_FRAMES`] (a pure cave with
/// none, say). The server resolves the exact same point independently, from the same cached
/// `objects.json` (`dungeons::DungeonInstances::exit`), so the two can never disagree.
pub fn rebuild_exit_marker(
    mut commands: Commands,
    assets: Option<Res<MarkerAssets>>,
    current: Res<CurrentWorld>,
    existing: Query<Entity, With<ExitMarker>>,
    doors: Query<(&GlobalTransform, &crate::objects::WorldObject)>,
    me: Query<(&avian3d::prelude::Position, Option<&shared::net::Transit>), With<LocalPlayer>>,
    mut waited: Local<u32>,
    mut hl_exit: Local<HlExit>,
) {
    let Some(assets) = assets else { return };
    match &*current {
        CurrentWorld::Dungeon(key) if existing.is_empty() => {
            // The Room of Requirement: HL's own way out (`BP_LevelChange_Hogwarts` at its door
            // back to the castle), resolved from the install exactly as the server does
            // (`server::dungeons`' build thread), so both agree on where the way out is.
            if data::is_room_of_requirement(key) {
                if hl_exit.key != *key {
                    let k = key.clone();
                    *hl_exit = HlExit {
                        key: key.clone(),
                        task: Some(bevy::tasks::AsyncComputeTaskPool::get().spawn(async move {
                            crate::world::direct::shared_provider().ok().and_then(|p| hlassets::worldindex::level_change_exit(&p, &k)).map(|(t, _)| Vec3::from(t))
                        })),
                        at: None,
                    };
                }
                if let Some(t) = hl_exit.task.as_mut() {
                    if !t.is_finished() {
                        return;
                    }
                    let at = bevy::tasks::block_on(t);
                    hl_exit.task = None;
                    info!("dungeons: {key}: HL's exit {}", at.map_or_else(|| "not found; using the nearest door".to_owned(), |p| format!("at ({:.1}, {:.1}, {:.1})", p.x, p.y, p.z)));
                    hl_exit.at = at;
                }
            }
            // HL's exit actor already stands ~1.6 m over the floor (the room's door), where the
            // beacon of an ordinary door (its pivot + 1.3 m) would be: placed as is.
            let hl_door = hl_exit.at.filter(|_| hl_exit.key == *key).map(|p| p - Vec3::Y * 1.3);
            let nearest = hl_door.or_else(|| doors.iter().filter(|(_, o)| o.family == "door").map(|(gt, _)| gt.translation()).min_by(|a, b| a.length_squared().total_cmp(&b.length_squared())));
            let pos = match nearest {
                // The door's own root pivot sits near floor height; raise the beacon to match the
                // Overland entrance markers' own `+ Vec3::Y * 1.3` (`rebuild_overland_markers`).
                Some(p) => p + Vec3::Y * 1.3,
                None if *waited < DOOR_WAIT_FRAMES => {
                    *waited += 1;
                    return;
                }
                // No door: the stand-in sits relative to where we landed (the server's
                // `DungeonInstances::exit` uses the first arrival's landing the same way), not to
                // the local origin, whose floor can be metres away (Castle_Dungeon_19: y 19.3).
                None => match me.single() {
                    Ok((_, Some(t))) if t.active => return,
                    Ok((p, _)) => p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT + data::LOCAL_EXIT_MARKER,
                    Err(_) => data::LOCAL_EXIT_MARKER,
                },
            };
            *waited = 0;
            commands.spawn((
                Marker { name: super::data::EXIT_TOKEN.into() },
                ExitMarker,
                Mesh3d(assets.mesh.clone()),
                MeshMaterial3d(assets.exit.clone()),
                Transform::from_translation(pos),
                cylinder_visibility(),
                NotShadowCaster,
            ));
        }
        CurrentWorld::Overland => {
            *waited = 0;
            for e in &existing {
                commands.entity(e).despawn();
            }
        }
        _ => {}
    }
}

/// [`rebuild_exit_marker`]'s Room of Requirement exit lookup (one background read of the world's
/// root map, kept for the session per world key).
#[derive(Default)]
pub struct HlExit {
    key: String,
    task: Option<bevy::tasks::Task<Option<Vec3>>>,
    at: Option<Vec3>,
}

/// The nearest marker in reach, for the prompt and for E to use.
#[derive(Resource, Default)]
pub struct NearMarker(pub Option<String>);

pub fn proximity_prompt(player: Query<&GlobalTransform, With<LocalPlayer>>, markers: Query<(&GlobalTransform, &Marker)>, mut near: ResMut<NearMarker>) {
    let Ok(gt) = player.single() else {
        near.0 = None;
        return;
    };
    let p = gt.translation();
    near.0 = markers.iter().map(|(mgt, m)| (mgt.translation().distance(p), m)).filter(|(d, _)| *d <= data::REACH_M).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, m)| m.name.clone());
}

/// HL's interaction prompt (`UI_BP_InteractButton`) over the marker in reach (authenticity
/// pass; only with HL's screens on).
pub fn hl_prompt(mut commands: Commands, near: Res<NearMarker>, hl: Option<Res<crate::hlui::HlUi>>, markers: Query<(Entity, &Marker, Has<crate::hlui::world::HlWorldWidget>)>) {
    let Some(hl) = hl.filter(|_| crate::hlui::enabled()) else { return };
    for (e, m, has) in &markers {
        let want = near.0.as_deref() == Some(m.name.as_str());
        if want && !has {
            // HL's own place name where its string table has one.
            let line = if m.name == data::EXIT_TOKEN { "[E] Leave".to_owned() } else { format!("[E] Enter {}", hl.loc(&m.name).unwrap_or(&m.name)) };
            commands.entity(e).insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 1.6).text("DisplayText", line));
        } else if !want && has {
            commands.entity(e).remove::<crate::hlui::world::HlWorldWidget>();
        }
    }
}

/// HL's own world beacon (`VFX_NS_World_Beacon_YellowLoop`: the light pillar, rising sparks and
/// light HL raises over map waypoints) on an Overland entrance, and HL's white mission beacon
/// (`VFX_NS_Mission_Beacon_WhiteLoop`) on the way out of a dungeon (authenticity pass). The
/// glowing cylinder stays only until the spell library has the systems loaded.
pub const BEACON_ENTRANCE: &str = "/Game/VFX/UI/Overland_Map/World/VFX_NS_World_Beacon_YellowLoop";
pub const BEACON_EXIT: &str = "/Game/VFX/UI/Guide/VFX_NS_Mission_Beacon_WhiteLoop";

/// The ground point of a marker (beacons stand on it), child of the marker.
#[derive(Component)]
pub struct BeaconFoot(Vec<Entity>);

/// A tracked map icon this close (UE cm) to an entrance tracks that entrance, when the keys
/// differ (the map icon sits at the row's `BeaconX/YPos`, the marker at the door).
const TRACK_MATCH_CM: f32 = 3000.0;

/// Whether an Overland entrance raises its beacon, as HL does (`dungeons.beacon_mode`): `tracked`
/// (the entrance is the map waypoint), `near` (`dist_m` within `near_m`; `None` = no player /
/// camera yet), either for `tracked+near`, or `always`. An unknown mode falls back to the default.
pub(crate) fn beacon_wanted(mode: &str, near_m: f32, dist_m: Option<f32>, tracked: bool) -> bool {
    let near = dist_m.is_some_and(|d| d <= near_m);
    match mode {
        "always" => true,
        "tracked" => tracked,
        "near" => near,
        _ => tracked || near,
    }
}

/// Ends a beacon's effects: what is alive finishes, then the library despawns them
/// (`objects::ambient_fx::drive`'s stop).
fn stop_effects(commands: &mut Commands, fx: &mut Vec<Entity>, effects: &mut Query<&mut crate::spellvfx::Effect>) {
    for e in fx.drain(..) {
        if let Ok(mut f) = effects.get_mut(e) {
            f.max_age = 0.0;
        }
        commands.entity(e).try_insert(crate::spellvfx::StopEffect);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn hl_beacons(
    mut commands: Commands,
    lib: Option<Res<crate::spellvfx::Library>>,
    mut markers: Query<(Entity, &Marker, &GlobalTransform, &mut Visibility, Option<&Children>)>,
    mut feet: Query<(Entity, &mut BeaconFoot)>,
    mut effects: Query<&mut crate::spellvfx::Effect>,
    me: Query<&GlobalTransform, (With<LocalPlayer>, Without<Marker>)>,
    cams: Query<(&GlobalTransform, &Camera), (With<Camera3d>, Without<Marker>)>,
    map: Option<Res<crate::hlui::map::HlMapUi>>,
    map_data: Option<Res<crate::hlui::mapdata::MapData>>,
    ws: Option<Res<crate::world::stream::WorldStream>>,
) {
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let mode = shared::net::dungeon_tuning::BEACON_MODE.get();
    let near_m = shared::net::dungeon_tuning::BEACON_NEAR_M.get();
    // Near = the local player; the active camera until the player exists.
    let from = me.single().ok().map(|t| t.translation()).or_else(|| cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()));
    let tracked = map.as_deref().zip(map_data.as_deref()).and_then(|(m, d)| m.tracked(d));
    let origin = crate::hlui::map::origin(&ws);
    for (e, m, gt, mut vis, kids) in &mut markers {
        let exit = m.name == data::EXIT_TOKEN;
        let path = if exit { BEACON_EXIT } else { BEACON_ENTRANCE };
        if crate::spellvfx::extra_emitters(&lib, path).is_none_or(|(r, _)| r == 0) {
            continue;
        }
        let foot = kids.into_iter().flatten().find(|k| feet.contains(**k)).copied();
        let Some(foot) = foot else {
            commands.spawn((Name::new("HL beacon foot"), BeaconFoot(vec![]), Transform::from_translation(-Vec3::Y * 1.3), Visibility::default(), ChildOf(e)));
            continue;
        };
        if *vis != Visibility::Hidden {
            *vis = Visibility::Hidden;
        }
        let Ok((_, mut f)) = feet.get_mut(foot) else { continue };
        f.0.retain(|x| effects.contains(*x));
        let at = gt.translation() - Vec3::Y * 1.3;
        // The way out of a dungeon always shows; an Overland entrance only as HL shows it.
        let is_tracked = tracked.is_some_and(|(k, ue)| k.eq_ignore_ascii_case(&m.name) || ue.distance(crate::hlui::map::bevy_to_ue(at, origin)) <= TRACK_MATCH_CM);
        let want = exit || beacon_wanted(&mode, near_m, from.map(|p| p.distance(at)), is_tracked);
        if !want {
            if !f.0.is_empty() {
                stop_effects(&mut commands, &mut f.0, &mut effects);
            }
            continue;
        }
        if f.0.is_empty() {
            f.0 = crate::spellvfx::play_system_with(&mut commands, &lib, path, at, Vec3::Y, Some(foot), 1.0, &[("User.LightScale", &[1.0])], &[]).effects;
        }
    }
}

/// E, in reach of a marker: the request to send (handled by `travel::send_requests`).
#[derive(Message, Clone, Debug)]
pub struct DungeonEnterInput(pub String);

pub fn send_enter_input(keys: Option<Res<ButtonInput<KeyCode>>>, blocked: Option<Res<InputBlocked>>, near: Res<NearMarker>, mut out: MessageWriter<DungeonEnterInput>) {
    if blocked.is_some_and(|b| b.0) {
        return;
    }
    let Some(keys) = keys else { return };
    if !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)) {
        return;
    }
    if let Some(name) = &near.0 {
        out.write(DungeonEnterInput(name.clone()));
    }
}

#[cfg(test)]
mod sealed_tests {
    use super::*;

    /// HL's gating of the entrance beacon (`dungeons.beacon_mode` / `dungeons.beacon_near_m`).
    #[test]
    fn beacon_gating_matches_hl() {
        let far = Some(120.0);
        let close = Some(25.0);
        // Default: tracked or near.
        assert!(!beacon_wanted("tracked+near", 40.0, far, false));
        assert!(beacon_wanted("tracked+near", 40.0, far, true));
        assert!(beacon_wanted("tracked+near", 40.0, close, false));
        assert!(!beacon_wanted("tracked+near", 40.0, None, false), "no player yet: nothing near");
        assert!(beacon_wanted("tracked+near", 40.0, Some(40.0), false), "the edge counts");
        // Single conditions.
        assert!(!beacon_wanted("tracked", 40.0, close, false));
        assert!(beacon_wanted("tracked", 40.0, far, true));
        assert!(beacon_wanted("near", 40.0, close, false));
        assert!(!beacon_wanted("near", 40.0, far, true));
        assert!(beacon_wanted("near", 200.0, far, false), "the radius is the property");
        // Always, and the default for an unknown mode.
        assert!(beacon_wanted("always", 40.0, None, false));
        assert!(!beacon_wanted("bogus", 40.0, far, false));
        // The properties exist with HL's defaults, replicated.
        shared::net::dungeon_tuning::register();
        assert_eq!(shared::net::dungeon_tuning::BEACON_MODE.get(), "tracked+near");
        assert_eq!(shared::net::dungeon_tuning::BEACON_NEAR_M.get(), 40.0);
        let d = shared::props::decl("dungeons.beacon_mode").unwrap();
        assert_eq!(d.meta.scope, shared::props::Scope::Replicated);
        let mut layers = shared::props::Layers::default();
        assert!(layers.set_console("dungeons.beacon_mode", &shared::props::PropValue::Str("sometimes".into())).is_err());
    }

    /// The exit marker system (now with the Room of Requirement's HL exit lookup) initialises.
    #[test]
    fn rebuild_exit_marker_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(rebuild_exit_marker);
        s.initialize(&mut w);
    }

    /// Sealed entrances (`dungeons.disabled`, replicated) get no beacon, and a changed list takes
    /// effect at once (the server's `PropertySync` writes the same registry).
    #[test]
    fn sealed_entrances_have_no_beacon() {
        let m = |name: &str| data::DungeonMarker { dungeon_name: name.into(), world_key: name.into(), is_exit: false, pos: Vec3::ZERO, yaw: 0.0 };
        let all = vec![m("Azkaban_Dungeon"), m("Pensieve_Tomb_2"), m("Cav_Dungeon_03")];
        let names = |v: Vec<&data::DungeonMarker>| v.into_iter().map(|m| m.world_key.clone()).collect::<Vec<_>>();
        assert_eq!(names(open_entrances(&all)), ["Cav_Dungeon_03"]);
        shared::net::dungeon_tuning::register();
        let mut layers = shared::props::Layers::default();
        layers.set_console("dungeons.disabled", &shared::props::PropValue::ListS(vec!["Cav_Dungeon_03".into()])).unwrap();
        assert_eq!(names(open_entrances(&all)), ["Azkaban_Dungeon", "Pensieve_Tomb_2"]);
        layers.reset_console("dungeons.disabled").unwrap();
        assert_eq!(names(open_entrances(&all)), ["Cav_Dungeon_03"]);
    }
}
