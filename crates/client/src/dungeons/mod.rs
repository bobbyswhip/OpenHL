//! Dungeons & separate worlds (backlog item 4, docs/design/dungeons.md): entrance/exit markers
//! in the Overland, the enter/exit request, and the world swap once the server starts a
//! transition. Networked play only (`openhl play --connect`), server-authoritative like
//! `floo` — see `server::dungeons`' module doc for the enter/exit flow this watches through
//! [`shared::net::DungeonFx`], and `client::floo::travel` for the loading overlay this reuses.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod data;
pub mod inventory;
pub mod markers;
pub mod movers;
pub mod net;
pub mod travel;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, block_on},
};

/// Every entrance/exit marker this client's world has (empty until the background load finishes).
#[derive(Resource, Default)]
pub struct DungeonMarkers(pub Vec<data::DungeonMarker>);

#[derive(Resource)]
struct LoadTask(bevy::tasks::Task<anyhow::Result<Vec<data::DungeonMarker>>>);

pub struct DungeonsPlugin;

impl Plugin for DungeonsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(movers::MoversPlugin)
            .init_resource::<DungeonMarkers>()
            .init_resource::<markers::NearMarker>()
            .init_resource::<travel::PendingDungeon>()
            .init_resource::<travel::AwaitingWorld>()
            .init_resource::<travel::CurrentWorld>()
            .init_resource::<travel::StagedSwap>()
            .init_resource::<net::PendingUseId>()
            .add_message::<markers::DungeonEnterInput>()
            .add_systems(Startup, markers::setup_assets)
            .add_systems(
                Update,
                (
                    start_load.run_if(resource_added::<crate::world::stream::WorldStream>),
                    poll_load,
                    markers::rebuild_overland_markers,
                    markers::rebuild_exit_marker,
                    markers::proximity_prompt,
                    markers::hl_prompt,
                    markers::hl_beacons,
                    markers::send_enter_input,
                    travel::prewarm_near,
                    travel::send_requests,
                    travel::watch_fx,
                    travel::reconcile_world,
                    travel::run_swap,
                    net::send_use_ids,
                    net::apply_locks,
                    net::gate_blockers,
                    net::sealed_door_blockers,
                    net::log_state,
                    net::log_directional_lights,
                )
                    .chain()
                    .in_set(super::net::NetSet),
            );
    }
}

/// Once the world streamer is up, loads `DungeonEntrances` on a background thread (pak
/// extraction / sqlite open can take a moment on a cold cache) — same posture as `floo::start_load`.
fn start_load(mut commands: Commands, ws: Res<crate::world::stream::WorldStream>) {
    let origin: [f32; 3] = ws.world.origin_ue_cm.as_deref().and_then(|o| o.try_into().ok()).unwrap_or([354430.0, -443246.0, -83000.0]);
    let task = AsyncComputeTaskPool::get().spawn(async move {
        let install = hlassets::locate::find_install()?;
        let db = hlassets::gamedb::GameDb::open(&install)?;
        let rows = db.dungeon_entrance_rows()?;
        Ok(data::markers_from_rows(rows, origin))
    });
    commands.insert_resource(LoadTask(task));
}

fn poll_load(mut commands: Commands, mut task: Option<ResMut<LoadTask>>, mut markers: ResMut<DungeonMarkers>) {
    let Some(t) = &mut task else { return };
    if !t.0.is_finished() {
        return;
    }
    match block_on(&mut t.0) {
        Ok(m) => {
            info!("dungeons: {} entrance/exit marker(s)", m.len());
            markers.0 = m;
        }
        Err(e) => warn!("dungeons: no entrance data ({e:#})"),
    }
    commands.remove_resource::<LoadTask>();
}
