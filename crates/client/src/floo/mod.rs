//! Floo fast travel + map (docs/design/floo-map.md, backlog item 3): the map screen (`M`),
//! Floo point discovery/persistence and the travel flow (flame VFX/SFX, loading transition,
//! arrival facing). Networked play only (`openhl play --connect`) — the data, the discovery
//! and the teleport itself are all server-authoritative (`server::floo`); see that module's doc
//! for the two-phase hold this watches through [`shared::net::FlooFx`].

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod data;
pub mod discovery;
pub mod map_ui;
pub mod prompt;
pub mod travel;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, block_on},
};

/// Every Floo point this client's world has (empty until the background load finishes).
#[derive(Resource, Default)]
pub struct FlooPoints(pub Vec<data::FlooPoint>);

/// This client's carried Floo Powder (0 if the sync hasn't landed yet) — shared by both map
/// screens (`map_ui`, `hlui::map`).
pub fn powder_count(inv: Option<&crate::inventory::PlayerInventory>) -> u32 {
    inv.and_then(|i| i.items.iter().find(|s| s.id == shared::inventory::FLOO_POWDER_ID)).map_or(0, |s| s.qty)
}

/// Owner's ask (2026-10-02): "Travel disabled with a clear reason" — a client-side precheck of
/// the same two rules `server::floo::receive_requests` enforces (departure range, then cost), so
/// either map screen can say why *before* round-tripping. Purely advisory: the server re-checks
/// everything and is who actually refuses a trip that slips past this (e.g. stale
/// `discovery::Discovery`/inventory just after a change).
pub fn travel_reason(feet: Vec3, points: &FlooPoints, discovered: &std::collections::HashSet<String>, powder: u32, dest: &data::FlooPoint) -> Option<String> {
    // The Room of Requirement's row (guidance pass) is a destination only, never a flame to leave from.
    let near = discovered.iter().filter_map(|n| points.0.iter().find(|p| &p.name == n)).filter(|p| p.name != data::ROOM_POINT).any(|p| p.pos.distance(feet) <= data::INTERACT_M);
    if !near {
        return Some("Stand at a Floo Flame to travel".to_owned());
    }
    let cost = data::floo_cost(&dest.world_name, feet.distance(dest.pos));
    (powder < cost).then(|| format!("Need Floo Powder ({cost} needed, {powder} carried)"))
}

/// Bot scripts (`net::bot`) have no UI/mouse to click; `openmap` / `floo <name>` steps push here
/// instead, for verification screenshots of the map screen and the travel flow without any OS
/// input injection (same posture as `net::bot`'s existing `shot <name>` -> `PendingShots`).
#[derive(Resource, Default)]
pub struct PendingBotUi(pub Vec<BotUiCmd>);

#[derive(Clone, Debug)]
pub enum BotUiCmd {
    OpenMap,
    CloseMap,
    Floo(String),
}

fn apply_bot_ui(mut pending: ResMut<PendingBotUi>, mut state: ResMut<map_ui::MapState>, mut root: Query<&mut Node, With<map_ui::MapRoot>>, mut travel: MessageWriter<travel::FlooTravelRequest>) {
    for cmd in pending.0.drain(..) {
        match cmd {
            BotUiCmd::OpenMap => {
                state.open = true;
                if let Ok(mut node) = root.single_mut()
                    && !crate::hlui::enabled()
                {
                    node.display = Display::Flex;
                }
            }
            BotUiCmd::CloseMap => {
                state.open = false;
                if let Ok(mut node) = root.single_mut()
                    && !crate::hlui::enabled()
                {
                    node.display = Display::None;
                }
            }
            BotUiCmd::Floo(name) => {
                travel.write(travel::FlooTravelRequest(name));
            }
        }
    }
}

#[derive(Resource)]
struct LoadTask(bevy::tasks::Task<anyhow::Result<Vec<data::FlooPoint>>>);

pub struct FlooPlugin;

impl Plugin for FlooPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<travel::FlooTravelRequest>()
            .init_resource::<FlooPoints>()
            .init_resource::<PendingBotUi>()
            .init_resource::<discovery::Discovery>()
            .init_resource::<map_ui::MapState>()
            .init_resource::<map_ui::BlockedFeedback>()
            .init_resource::<travel::TravelOverlay>()
            .init_resource::<travel::PendingFloo>()
            // `InputBlocked` is only ever inserted by the launcher ("absent = no effect" per its
            // own doc); `openhl play --connect` without the launcher never creates it, but the
            // map screen still needs somewhere to write "block input while I'm open".
            .init_resource::<crate::camera::InputBlocked>()
            .add_plugins(prompt::FlooPromptPlugin)
            .add_systems(Startup, (map_ui::build_root, map_ui::load_icons, travel::setup_assets, travel::build_overlay, discovery::load))
            .add_systems(
                Update,
                (
                    start_load.run_if(resource_added::<crate::world::stream::WorldStream>),
                    poll_load,
                    discovery::apply,
                    apply_bot_ui,
                    travel::send_requests,
                    travel::watch_fx,
                    travel::poll_arrival,
                    travel::update_overlay_ui,
                    // Never under the launcher's menus: `M` typed into a name there toggled the
                    // map's state (and `InputBlocked` with it) on every press (RC21 play-test).
                    map_ui::toggle.run_if(crate::launcher::gameplay_active),
                    map_ui::clicks,
                    map_ui::rebuild,
                    map_ui::update_canvas,
                    map_ui::update_header,
                )
                    .chain()
                    .in_set(super::net::NetSet),
            );
    }
}

/// Once the world streamer is up, loads `FastTravelLocations` on a background thread (pak
/// extraction / sqlite open can take a moment on a cold cache).
fn start_load(mut commands: Commands, ws: Res<crate::world::stream::WorldStream>) {
    let origin: [f32; 3] = ws.world.origin_ue_cm.as_deref().and_then(|o| o.try_into().ok()).unwrap_or([354430.0, -443246.0, -83000.0]);
    let region_bounds: Vec<(Vec3, Vec3)> = ws.regions.iter().filter(|r| r.kind != "global" && r.kind != "shell").filter_map(|r| r.bounds).collect();
    let task = AsyncComputeTaskPool::get().spawn(async move {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let rows = db.fast_travel_rows()?;
        // Guidance pass (fun-review backlog 4): HL's Room of Requirement row, a castle map point at the
        // Room's 7th-floor door (`OPENHL_ROR_FLOO=0`: filtered out, as before).
        let room = if shared::social::env_on("OPENHL_ROR_FLOO") {
            let door = db.dungeon_entrance_rows().ok().map(|r| crate::dungeons::data::markers_from_rows(r, origin)).and_then(|m| {
                m.iter().filter(|m| !m.is_exit && crate::dungeons::data::is_room_of_requirement(&m.world_key)).min_by_key(|m| m.dungeon_name != m.world_key).map(|m| m.pos)
            });
            data::room_point(&rows, door).map(|r| r.0)
        } else {
            None
        };
        let mut pts = data::points_from_rows(rows, origin, &region_bounds, 150.0);
        pts.extend(room);
        Ok(pts)
    });
    commands.insert_resource(LoadTask(task));
}

fn poll_load(mut commands: Commands, mut task: Option<ResMut<LoadTask>>, mut points: ResMut<FlooPoints>) {
    let Some(t) = &mut task else { return };
    if !t.0.is_finished() {
        return;
    }
    match block_on(&mut t.0) {
        Ok(pts) => {
            info!("floo: {} fast-travel points near this world", pts.len());
            points.0 = pts;
        }
        Err(e) => warn!("floo: no fast-travel points ({e:#})"),
    }
    commands.remove_resource::<LoadTask>();
}
