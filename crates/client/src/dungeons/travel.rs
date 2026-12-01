//! Dungeon transition, client half (docs/design/dungeons.md, backlog item 4): watches the local
//! player's replicated [`DungeonFx`] edges and swaps the whole world streamer to the destination
//! (`world::direct::enter_dungeon` / `leave_dungeon` + [`crate::world::stream::LoadWorld`]),
//! reusing `floo::travel`'s HL-style loading overlay (`crate::floo::travel::TravelOverlay`)
//! rather than building a second one — see that module's doc for the overlay/spinner itself.
//!
//! Sending the request lives here too: `markers::send_enter_input` only writes
//! [`markers::DungeonEnterInput`]; this turns it into the network message.

use std::path::PathBuf;

use bevy::{
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on},
};
use lightyear::prelude::MessageSender;
use shared::net::{DungeonEnterRequest, DungeonFx, ReliableChannel};

use super::{data, data::EXIT_TOKEN, markers::DungeonEnterInput};
use crate::camera::LocalPlayer;

/// Which world this client is currently rendering, switched once the destination's content has
/// actually streamed in (not when the server starts the transition — the overlay covers the gap).
#[derive(Resource, Default, Clone, Debug, PartialEq, Eq)]
pub enum CurrentWorld {
    #[default]
    Overland,
    Dungeon(String),
}

/// The marker name just sent to the server (the server only echoes the transition back via a
/// [`DungeonFx`] edge, not a dedicated message) — mirrors `floo::travel::PendingFloo`.
#[derive(Resource, Default)]
pub struct PendingDungeon(pub Option<String>);

/// The world dir the streamer should be serving once the current transition finishes (compared
/// against `WorldStream::dir`, not just `initial_ready`, so an already-ready *old* world can
/// never be mistaken for the new one on the very frame the swap starts).
#[derive(Resource, Default)]
pub(crate) struct AwaitingWorld(Option<PathBuf>);

impl AwaitingWorld {
    /// A world swap is still streaming its target's initial set (`crate::transit` waits on it).
    pub(crate) fn pending(&self) -> bool {
        self.0.is_some()
    }
}

#[derive(Resource)]
pub(crate) struct SwapTask {
    task: Task<anyhow::Result<PathBuf>>,
    target: CurrentWorld,
}

/// The map/marker UI wrote a [`DungeonEnterInput`]: sends the request and remembers the name for
/// [`watch_fx`].
pub fn send_requests(mut events: MessageReader<DungeonEnterInput>, mut pending: ResMut<PendingDungeon>, mut links: Query<&mut MessageSender<DungeonEnterRequest>, With<crate::net::NetClient>>) {
    for DungeonEnterInput(name) in events.read() {
        pending.0 = Some(name.clone());
        for mut tx in &mut links {
            tx.send::<ReliableChannel>(DungeonEnterRequest(name.clone()));
        }
    }
}

/// The local player's `entering`/`leaving` edges: starts the background world swap and raises
/// the shared loading overlay; clears it once the streamer confirms the destination is in.
pub fn watch_fx(
    mut commands: Commands,
    mut last_fx: Local<(u32, DungeonFx)>,
    q: Query<&DungeonFx, With<LocalPlayer>>,
    mut pending: ResMut<PendingDungeon>,
    mut overlay: ResMut<crate::floo::travel::TravelOverlay>,
    mut awaiting: ResMut<AwaitingWorld>,
    task: Option<ResMut<SwapTask>>,
    world_stream: Option<Res<crate::world::stream::WorldStream>>,
    mut swap: ResMut<StagedSwap>,
    mut current: ResMut<CurrentWorld>,
) {
    // A new online session (the launcher's Exit to Main Menu, then Play again) starts from no
    // edge: the last session's must not read as a transition.
    if last_fx.0 != crate::net::session() {
        *last_fx = (crate::net::session(), DungeonFx::default());
    }
    let last = &mut last_fx.1;
    let Ok(fx) = q.single() else { return };
    if fx.entering != last.entering || fx.leaving != last.leaving {
        let name = pending.0.take().unwrap_or_default();
        let leaving = name == EXIT_TOKEN || fx.leaving != last.leaving;
        // An entry nobody here asked for (resuming a saved character inside, an admin
        // `/dungeon send`): the destination isn't known yet — `reconcile_world` follows the
        // replicated `PlayerWorld` once the server switches it.
        if !leaving && name.is_empty() {
            *last = *fx;
            return;
        }
        overlay.active = true;
        overlay.label = if leaving { "the surface".into() } else { name.clone() };
        if leaving {
            crate::world::direct::leave_dungeon();
            if let Some(dir) = crate::world::direct::world_dir() {
                awaiting.0 = Some(dir.clone());
                swap.begin(dir);
            }
            *current = CurrentWorld::Overland;
        } else {
            let key = data::dungeon_world_key(&name);
            let t = AsyncComputeTaskPool::get().spawn({
                let key = key.clone();
                async move { crate::world::direct::enter_dungeon(&key) }
            });
            commands.insert_resource(SwapTask { task: t, target: CurrentWorld::Dungeon(key) });
        }
    }
    *last = *fx;

    if let Some(mut t) = task
        && t.task.is_finished()
    {
        match block_on(&mut t.task) {
            Ok(dir) => {
                awaiting.0 = Some(dir.clone());
                swap.begin(dir);
                *current = t.target.clone();
            }
            Err(e) => {
                warn!("dungeons: {e:#}");
                overlay.active = false;
            }
        }
        commands.remove_resource::<SwapTask>();
    }

    if overlay.active
        && let Some(target) = &awaiting.0
        && world_stream.is_some_and(|w| &w.dir == target && w.initial_ready)
    {
        overlay.active = false;
        awaiting.0 = None;
    }
}

/// The local player's replicated world changed without a matching [`watch_fx`] swap (a resumed
/// character, an admin `/dungeon send`, or anything else the server moved): swap the streamer to
/// it, behind the same overlay. A normal door trip never triggers this — by the time the server
/// switches `PlayerWorld`, `watch_fx` has already swapped (or is swapping) to the same world.
pub fn reconcile_world(
    mut commands: Commands,
    q: Query<&shared::net::PlayerWorld, (With<LocalPlayer>, Changed<shared::net::PlayerWorld>)>,
    task: Option<Res<SwapTask>>,
    mut current: ResMut<CurrentWorld>,
    mut overlay: ResMut<crate::floo::travel::TravelOverlay>,
    mut awaiting: ResMut<AwaitingWorld>,
    mut swap: ResMut<StagedSwap>,
) {
    let Ok(world) = q.single() else { return };
    let target = match world {
        shared::net::PlayerWorld::Overland => CurrentWorld::Overland,
        shared::net::PlayerWorld::Dungeon(k) => CurrentWorld::Dungeon(k.clone()),
    };
    if *current == target || task.as_ref().is_some_and(|t| t.target == target) {
        return;
    }
    info!("dungeons: the server moved us to {target:?}; swapping worlds");
    overlay.active = true;
    match target {
        CurrentWorld::Overland => {
            overlay.label = "the surface".into();
            crate::world::direct::leave_dungeon();
            if let Some(dir) = crate::world::direct::world_dir() {
                awaiting.0 = Some(dir.clone());
                swap.begin(dir);
            }
            *current = CurrentWorld::Overland;
        }
        CurrentWorld::Dungeon(key) => {
            overlay.label = key.clone();
            let t = AsyncComputeTaskPool::get().spawn({
                let key = key.clone();
                async move { crate::world::direct::enter_dungeon(&key) }
            });
            commands.insert_resource(SwapTask { task: t, target: CurrentWorld::Dungeon(key) });
        }
    }
}

/// Pre-warm reach (m): an Overland entrance this close starts materialising its dungeon world
/// on disk (`world::direct::prefetch_dungeon`, no swap), so the door's curtain only waits for
/// streaming, never for the cold build (HL keeps a dungeon's entrance cell resident as you walk up).
pub const PREWARM_M: f32 = 25.0;

/// `OPENHL_DUNGEON_PREWARM=0`: no proximity pre-warm (the request-time prefetch in `crate::transit` stays).
fn prewarm_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_DUNGEON_PREWARM").map_or(true, |v| v != "0"))
}

/// The world keys whose entrance lies within `reach` of `pos` and that were not pre-warmed yet
/// (each once, nearest first). Exit markers never count: their world is the one we are leaving.
pub fn prewarm_targets(markers: &[data::DungeonMarker], pos: Vec3, reach: f32, done: &std::collections::HashSet<String>) -> Vec<String> {
    let mut near: Vec<(f32, &str)> = markers.iter().filter(|m| !m.is_exit && !done.contains(&m.world_key)).map(|m| (m.pos.distance(pos), m.world_key.as_str())).filter(|(d, _)| *d <= reach).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<String> = vec![];
    for (_, k) in near {
        if !out.iter().any(|o| o == k) {
            out.push(k.to_owned());
        }
    }
    out
}

/// In the Overland, once a second: an entrance within [`PREWARM_M`] pre-warms its dungeon world
/// in the background (once per world per session).
pub fn prewarm_near(
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    mut done: Local<std::collections::HashSet<String>>,
    current: Res<CurrentWorld>,
    markers: Res<super::DungeonMarkers>,
    player: Query<&GlobalTransform, With<LocalPlayer>>,
) {
    let now = time.elapsed_secs();
    if now < *next || !prewarm_enabled() || *current != CurrentWorld::Overland || markers.0.is_empty() {
        return;
    }
    *next = now + 1.0;
    let Ok(gt) = player.single() else { return };
    for key in prewarm_targets(&markers.0, gt.translation(), PREWARM_M, &done) {
        done.insert(key.clone());
        info!("dungeons: near the {key} entrance; pre-warming its world");
        AsyncComputeTaskPool::get()
            .spawn(async move {
                if let Err(e) = crate::world::direct::prefetch_dungeon(&key) {
                    warn!("dungeons: pre-warm {key}: {e:#}");
                }
            })
            .detach();
    }
}

/// A world swap in two stages (dungeon-3: the windowed client ran out of VRAM in a second
/// dungeon): **release first, then load.** The source world's tiers are unloaded and the warm LRU
/// dropped, the despawns drain, then unused materials / textures are released (twice, a few frames
/// apart: textures only become unreferenced once their materials are gone); only then does the
/// streamer get the destination's `LoadWorld`. HL does the same behind its loading screen
/// (`FastTravel.FreeStreamingPool`); before, the destination streamed in while the source was still
/// resident, so a swap's peak was both worlds at once.
#[derive(Resource, Default)]
pub struct StagedSwap(Option<(PathBuf, u32, u32)>);

impl StagedSwap {
    pub fn begin(&mut self, dir: PathBuf) {
        self.0 = Some((dir, 0, 0));
    }

    /// Still releasing the source world (`crate::transit` keeps its curtain down and its
    /// destination focus off until the destination world is the one streaming).
    pub fn active(&self) -> bool {
        self.0.is_some()
    }
}

/// Frames to wait after the despawns drained before loading (the tier module's own release runs
/// 3 and 30 frames after the queue empties; ours runs at 5 and 40).
const RELEASE_FRAMES: u32 = 45;
/// Gives up waiting for the source's tiers to drain after this many frames (~10 s).
const SWAP_MAX_FRAMES: u32 = 600;

pub fn run_swap(
    mut commands: Commands,
    mut swap: ResMut<StagedSwap>,
    tiers: Option<ResMut<crate::world::tier::Tiers>>,
    mut load: MessageWriter<crate::world::stream::LoadWorld>,
    mut hold: Local<bool>,
) {
    let Some((dir, frames, total)) = swap.0.as_mut() else {
        if *hold {
            *hold = false;
            commands.insert_resource(crate::world::stream::StreamHold(false));
        }
        return;
    };
    if !*hold {
        *hold = true;
        commands.insert_resource(crate::world::stream::StreamHold(true));
    }
    let Some(mut tiers) = tiers else {
        load.write(crate::world::stream::LoadWorld { dir: dir.clone() });
        swap.0 = None;
        return;
    };
    *total += 1;
    if *total == 1 {
        let n = tiers.iter().count();
        tiers.unload_all();
        info!("dungeons: world swap: releasing the current world first ({n} tiers)");
    }
    // Unloaded tiers reach the warm LRU a frame or two later: keep emptying it.
    tiers.drop_warm();
    // (Bounded: a tier that never settles must not hold the swap behind the curtain forever.)
    if (tiers.busy() || tiers.iter().next().is_some()) && *total < SWAP_MAX_FRAMES {
        *frames = 0;
        return;
    }
    *frames += 1;
    if *frames == 5 || *frames == 40 {
        commands.queue(|world: &mut World| {
            let (m, t) = crate::hlmaterial::release_unused(world);
            info!("dungeons: world swap: released {m} materials, {t} textures");
        });
    }
    if *frames >= RELEASE_FRAMES {
        info!("dungeons: world swap: source released; loading {}", dir.display());
        load.write(crate::world::stream::LoadWorld { dir: dir.clone() });
        swap.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(name: &str, key: &str, exit: bool, pos: Vec3) -> data::DungeonMarker {
        data::DungeonMarker { dungeon_name: name.into(), world_key: key.into(), is_exit: exit, pos, yaw: 0.0 }
    }

    /// Nearest entrance first, each world once, exits and already-warmed worlds skipped.
    #[test]
    fn prewarm_targets_nearest_entrances_once() {
        let ms = [
            marker("Cav_Dungeon_05_EXIT", "Cav_Dungeon_05", true, Vec3::new(1.0, 0.0, 0.0)),
            marker("Cav_Dungeon_12", "Cav_Dungeon_12", false, Vec3::new(20.0, 0.0, 0.0)),
            marker("Biome_BOG_LD_P", "Sanctuary", false, Vec3::new(5.0, 0.0, 0.0)),
            marker("Study_LD_P", "Sanctuary", false, Vec3::new(6.0, 0.0, 0.0)),
            marker("Cav_Dungeon_03", "Cav_Dungeon_03", false, Vec3::new(400.0, 0.0, 0.0)),
        ];
        let mut done = std::collections::HashSet::new();
        assert_eq!(prewarm_targets(&ms, Vec3::ZERO, PREWARM_M, &done), ["Sanctuary", "Cav_Dungeon_12"]);
        done.insert("Sanctuary".to_owned());
        assert_eq!(prewarm_targets(&ms, Vec3::ZERO, PREWARM_M, &done), ["Cav_Dungeon_12"]);
        assert!(prewarm_targets(&ms, Vec3::new(0.0, 0.0, 900.0), PREWARM_M, &done).is_empty());
    }

    /// Separate worlds' tiers (`<rt>/worlds/<key>/...`) are told apart from the Overland's (no
    /// default sun there, `world::spawn_tier_lights`).
    #[test]
    fn separate_world_tier_dirs() {
        use std::path::Path;
        assert!(crate::world::is_separate_world_dir(Path::new("C:/cache/20773316/rt/worlds/Cairn_Dungeon_8/regions/dungeon/detail")));
        assert!(!crate::world::is_separate_world_dir(Path::new("C:/cache/20773316/rt/world/regions/ol_hn_au/detail")));
        assert!(!crate::world::is_separate_world_dir(Path::new("levels/courtyard")));
    }

    /// The system initialises and runs in a World (no markers, no player: a no-op, no panic).
    #[test]
    fn prewarm_near_runs_in_a_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<CurrentWorld>().init_resource::<super::super::DungeonMarkers>().add_systems(Update, prewarm_near);
        app.update();
        app.update();
    }
}
