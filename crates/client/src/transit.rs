//! Long-jump transitions, client half (docs/design/transitions.md): HL's fast-travel curtain.
//!
//! Every long jump — the console's `/tp`, Floo, dungeon doors, the KO respawn, the curfew escort
//! — is a server hold mirrored into the replicated [`Transit`] on our player. On a new `seq`:
//!
//! 1. **Depart**: Floo lets its flame play for a moment ([`TransitSettings::floo_flame_s`]), then
//!    the screen **covers** (fade to HL's loading screen; HL: `UCurtainSubsystem::LowerCurtain`).
//! 2. **Prefetch** (curtain down): the destination becomes the streaming focus, the areas'
//!    player point and the camera's pivot ([`StreamOverride`], [`PivotOverride`]), so its tiers,
//!    rooms, distance-streamed cells and texture mips load first, with the loader in HL's
//!    `EStreamingBehaviorMode::Loading`: bigger tier / spawn / upload / texture budgets while there
//!    is no gameplay on screen. The source keeps unloading behind the curtain (HL's
//!    `FastTravel.FreeStreamingPool` / unload-first travel type), despawns at a covered rate.
//! 3. **Hold**: our body sits exactly where the server pins it (`Transit::pinned_body`, zero
//!    velocity, after every physics step — the server does the same), input is off, and the
//!    curtain stays down until the gates hold: the server moved us to the destination, its near
//!    set is loaded and collidable (and everything within [`REVEAL_M`] spawned), ground under it,
//!    first textures, no pipeline compiling. Then we answer [`TransitReady`]; the server releases
//!    the body once its own collision is in too.
//! 4. **Reveal**: fade in; the remaining source unloads go on at a gentle despawn rate.
//!
//! Each transition logs one `transit #n summary` line (timeline + the 10 s after the reveal:
//! worst frame, hitches, despawn backlog, texture pool) for docs/design/transitions.md's numbers.
//! `OPENHL_TRANSIT=0`: no curtain / hold / pins (the old behaviour), timings still logged.
//! `OPENHL_TRANSIT_SHOTS=<dir>`: screenshots of the curtain and of each arrival.

#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::{path::PathBuf, time::Instant};

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, save_to_disk},
};
use lightyear::prelude::{ConfirmedHistory, MessageSender, PredictionSystems};
use shared::{
    Character, PlayerInput,
    net::{CLIENT_ONLY_LAYER, PlayerWorld, ReliableChannel, Transit, TransitKind, TransitReady},
    worldcol::{CollisionFocus, WorldCollision},
};

use crate::{
    camera::{LocalPlayer, PivotOverride, Playable},
    ui_theme::{self, FontRole, HlProgress, UiTheme},
    world::{
        stream::{StreamFocus, StreamOverride, StreamSettings, WorldStream},
        tier::{TierKey, TierKind, TierSettings, Tiers},
    },
};

/// Wanted detail tiers within this of the destination are spawned complete before the reveal
/// (incl. distance-streamed cells in reach) — HL's base / render tile layer distance, as for the
/// first load (`stream::initial_near_m`). Beyond it a detail-bound region shows its proxy
/// (HLOD) at the reveal and swaps to detail after it, as HL's LOD levels do.
pub const DETAIL_HOLD_M: f32 = 290.0;
/// The near set (loaded + collidable): the loading screen's `NEAR_M`.
const NEAR_M: f32 = crate::loadscreen::NEAR_M;
/// Frames in a row with no pipeline compiling.
const PIPELINES_QUIET_FRAMES: u32 = 10;
/// Frames the streamer must have measured from the destination before its gates count.
const FOCUSED_FRAMES: u32 = 6;
/// The covered budgets' share on the first covered frame (ramps up while frames stay short).
const INITIAL_PACE: f32 = 0.25;
/// After the reveal: measured window.
const AFTER_S: f32 = 10.0;
/// A world-swap jump's drawable gates give up only this long after the jump started (white-dungeon
/// root cause, 2026-10-16: a cave's one tier arrives 10-40 s in on a cold cache and a blended layers
/// pipeline takes 12-17 s to compile, so the 10 s stall give-up revealed the clear colour).
const DRAWABLE_CAP_S: f32 = 90.0;
/// Frames in a row the destination must be drawn with nothing compiling (and the transit's exposure
/// snapping every frame, `render::postfx::transit_exposure`) before a world-swap jump reveals.
const EXPOSURE_SNAP_FRAMES: u32 = 12;
/// Arrival pass: a release further than this from the gated destination re-gates there.
const ARRIVAL_MOVED_M: f32 = 1.0;
/// Arrival pass: the longest the curtain waits after a release for the released spot's own near set
/// and ground (`OPENHL_ARRIVAL_HOLD_CAP_S`).
const ARRIVAL_HOLD_CAP_S: f32 = 20.0;
/// Transit hardening: a world-swap jump that has arrived in the world we already render, with no
/// swap running or pending, for this long is a jump inside one world (RC60: a stale Dungeon kind;
/// a world swap that never starts never finishes): it goes on as an in-world teleport.
const SAME_WORLD_GRACE_S: f32 = 2.0;
/// Transit hardening: no curtain outlives this many seconds since its jump started
/// (`OPENHL_TRANSIT_FAILSAFE_S`, 0 = never). Past every legitimate wait: a dungeon hold (30 s) plus
/// the settle cap (180 s after arriving) plus the server's own answer timeout.
const FAILSAFE_S: f32 = 300.0;
/// ...nor this long after the server released the jump without our answer (it gave up on us, so
/// nothing is still loading that the curtain is waiting for).
const FAILSAFE_AFTER_RELEASE_S: f32 = 30.0;
/// Arrival pass: the server's body counts as standing (so ours may be held where it is) below this
/// speed (m/s).
const ARRIVAL_STILL_MPS: f32 = 0.5;
/// Readbacks of the drawn destination that must agree before a world-swap jump reveals.
const EXPOSURE_SAMPLES: usize = 3;
/// How far (EV) those readbacks' exposure and pre-clamp meter may spread and still count as converged.
const EXPOSURE_CONVERGED_EV: f32 = 0.5;
/// Frames between exposure readbacks while the curtain waits on them (the default is ~120).
const EXPOSURE_READBACK_FRAMES: u32 = 3;

/// One lit histogram bin (1..=63) holds at least 98 % of all pixels: a flat frame.
pub(crate) fn flat_histogram(bins: &[u32]) -> bool {
    let total: u64 = bins.iter().map(|&b| b as u64).sum();
    total > 0 && bins.iter().skip(1).any(|&b| b as u64 * 100 >= total * 98)
}

/// The last `EXPOSURE_SAMPLES` readbacks (exposure stops, pre-clamp meter EV) agree within
/// `EXPOSURE_CONVERGED_EV`. A meter of `None` (every pixel under the histogram: a black frame)
/// must be `None` in all of them.
fn exposure_converged(samples: &[(f32, Option<f32>)]) -> bool {
    if samples.len() < EXPOSURE_SAMPLES {
        return false;
    }
    let last = &samples[samples.len() - EXPOSURE_SAMPLES..];
    let spread = |it: &mut dyn Iterator<Item = f32>| {
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for x in it {
            if !x.is_finite() {
                return f32::INFINITY;
            }
            lo = lo.min(x);
            hi = hi.max(x);
        }
        hi - lo
    };
    let metered = last.iter().filter(|s| s.1.is_some()).count();
    spread(&mut last.iter().map(|s| s.0)) <= EXPOSURE_CONVERGED_EV
        && (metered == 0 || (metered == last.len() && spread(&mut last.iter().filter_map(|s| s.1)) <= EXPOSURE_CONVERGED_EV))
}

#[derive(Resource, Clone, Debug)]
pub struct TransitSettings {
    pub enabled: bool,
    pub fade_out_s: f32,
    pub fade_in_s: f32,
    /// Floo: the flame plays this long before the curtain falls (the server holds ≥ 1.2 s).
    pub floo_flame_s: f32,
    /// Safety cap only (HL's loading screen holds until ready): after this long since arriving the
    /// curtain lifts whatever is missing, with a loud warning listing it.
    pub settle_timeout_s: f32,
    /// Tier entity despawns per frame behind the curtain / for [`Self::gentle_s`] after it.
    pub covered_despawns: usize,
    /// Tiers parsing / loading at once behind the curtain. 48 (was 12): the big near tiers held all 12
    /// slots while ~290 small ones waited to parse (render-86 j7); render-89 revealed earlier in 6/8.
    pub covered_max_loading: usize,
    pub gentle_despawns: usize,
    pub gentle_s: f32,
    /// CPU→GPU upload cap (MiB per frame) behind the curtain.
    pub covered_upload_mib: f32,
    /// World camera off behind the curtain until the destination is in (`OPENHL_TRANSIT_CAMERA_OFF=0`: never).
    pub camera_off: bool,
    pub shots: Option<PathBuf>,
    /// A jump that swaps worlds (into a cave / Azkaban / the Room of Requirement, or back out to
    /// the Overland) keeps the curtain down until the destination is drawable: its own tier in, its
    /// pipelines compiled (Bevy's and the warm-up's backlog) and the exposure snapped on the drawn
    /// frame, with [`Self::drawable_cap_s`] as the only give-up (`OPENHL_TRANSIT_WAIT_DRAWABLE=0`:
    /// the 10 s stall give-up of every gate, which revealed undrawn worlds, the clear colour).
    pub wait_drawable: bool,
    /// The drawable gates' safety cap for those jumps, seconds since the jump started
    /// (`OPENHL_TRANSIT_DRAWABLE_CAP_S`, default 90).
    pub drawable_cap_s: f32,
    /// The drawable gate also waits for the read-back auto exposure and pre-clamp meter to agree
    /// within [`EXPOSURE_CONVERGED_EV`] over [`EXPOSURE_SAMPLES`] readbacks of the drawn destination
    /// (`OPENHL_TRANSIT_WAIT_EXPOSURE=0`: frames only, as the first drawable-gate round).
    pub wait_exposure: bool,
    /// Arrival pass: the server released the body somewhere other than where the gates looked
    /// (more than [`ARRIVAL_MOVED_M`] off): the curtain stays down and the predicted body is held
    /// where the server's stands until the near set and ground are in *there* too, at most
    /// [`Self::arrival_hold_cap_s`] after the release (`OPENHL_ARRIVAL_HOLD=0`: reveal at once, as
    /// before: the prediction fell through the not-yet-streamed floor for ~8 s of rollbacks).
    pub arrival_hold: bool,
    pub arrival_hold_cap_s: f32,
    /// Transit hardening: a world-swap jump into the world we already render degrades to an
    /// in-world teleport after [`SAME_WORLD_GRACE_S`] (`OPENHL_TRANSIT_SAME_WORLD_DEGRADE=0`: it
    /// waits for a swap that never comes, as in RC60).
    pub same_world_degrade: bool,
    /// Transit hardening: the curtain's fail-safe, seconds since the jump started
    /// (`OPENHL_TRANSIT_FAILSAFE_S`, default [`FAILSAFE_S`]; 0 = never, as before).
    pub failsafe_s: f32,
    /// Arrival pass: the covered stream focus is the held body's point, not its feet
    /// (`OPENHL_ARRIVAL_BODY_FOCUS=0`: the feet, as before).
    pub body_focus: bool,
}

impl Default for TransitSettings {
    fn default() -> Self {
        let env_f = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f32>().ok());
        TransitSettings {
            enabled: std::env::var("OPENHL_TRANSIT").map_or(true, |v| v != "0"),
            fade_out_s: 0.3,
            fade_in_s: 0.6,
            floo_flame_s: 0.8,
            settle_timeout_s: env_f("OPENHL_TRANSIT_SETTLE_S").unwrap_or(180.0),
            // P07 (render-78 T: a 154k-entity source drained at 3000/frame through ~300 ms frames, ~15 s
            // of curtain; the whole drain costs ~245 ms of despawn work): 25000/frame behind the curtain.
            covered_despawns: env_f("OPENHL_TRANSIT_COVERED_DESPAWNS").map_or(25000, |v| v as usize),
            covered_max_loading: env_f("OPENHL_TRANSIT_MAX_LOADING").map_or(48, |v| v as usize),
            gentle_despawns: env_f("OPENHL_TRANSIT_GENTLE_DESPAWNS").map_or(300, |v| v as usize),
            gentle_s: 15.0,
            covered_upload_mib: env_f("OPENHL_TRANSIT_UPLOAD_MIB").unwrap_or(64.0),
            camera_off: std::env::var("OPENHL_TRANSIT_CAMERA_OFF").map_or(true, |v| v != "0"),
            shots: std::env::var("OPENHL_TRANSIT_SHOTS").ok().filter(|s| !s.is_empty()).map(PathBuf::from),
            wait_drawable: std::env::var("OPENHL_TRANSIT_WAIT_DRAWABLE").map_or(true, |v| v.trim() != "0"),
            drawable_cap_s: env_f("OPENHL_TRANSIT_DRAWABLE_CAP_S").filter(|v| *v > 0.0).unwrap_or(DRAWABLE_CAP_S),
            wait_exposure: std::env::var("OPENHL_TRANSIT_WAIT_EXPOSURE").map_or(true, |v| v.trim() != "0"),
            arrival_hold: std::env::var("OPENHL_ARRIVAL_HOLD").map_or(true, |v| v.trim() != "0"),
            arrival_hold_cap_s: env_f("OPENHL_ARRIVAL_HOLD_CAP_S").filter(|v| *v > 0.0).unwrap_or(ARRIVAL_HOLD_CAP_S),
            body_focus: std::env::var("OPENHL_ARRIVAL_BODY_FOCUS").map_or(true, |v| v.trim() != "0"),
            same_world_degrade: std::env::var("OPENHL_TRANSIT_SAME_WORLD_DEGRADE").map_or(true, |v| v.trim() != "0"),
            failsafe_s: env_f("OPENHL_TRANSIT_FAILSAFE_S").filter(|v| *v >= 0.0).unwrap_or(FAILSAFE_S),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    /// Floo flame on screen; the curtain isn't down yet.
    Departing,
    /// Fading to the loading screen.
    Covering,
    /// Curtain down: prefetch + gates.
    Held,
    /// Fading back in.
    Revealing,
}

/// Gate indices (timeline order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Arrived,
    World,
    Near,
    Ground,
    /// Everything the camera will see: every wanted detail tier within [`DETAIL_HOLD_M`] spawned
    /// complete (distance-streamed cells in reach included), every other wanted tier drawn (a
    /// detail-bound region beyond it at least as its proxy / HLOD), always-loaded shells and
    /// globals in.
    View,
    /// No multi-LOD mesh near the destination is drawing a coarser LOD because its LOD0 was
    /// evicted (`tier::lod0_residency`) and hasn't reloaded.
    Lod0,
    /// The source's despawn queue has (nearly) drained: nothing of it is left to unload at frame
    /// rate after the reveal (tester transit-1: 43k left at the reveal = 140-350 ms frames).
    Unloaded,
    Textures,
    Pipelines,
}

const GATES: [Gate; 9] = [Gate::Arrived, Gate::World, Gate::Near, Gate::Ground, Gate::View, Gate::Lod0, Gate::Unloaded, Gate::Textures, Gate::Pipelines];
/// Despawns still queued that count as unloaded.
const UNLOADED_OK: usize = 1500;

impl Gate {
    fn name(self) -> &'static str {
        match self {
            Gate::Arrived => "arrived",
            Gate::World => "world",
            Gate::Near => "near",
            Gate::Ground => "ground",
            Gate::View => "view set",
            Gate::Lod0 => "LOD0",
            Gate::Unloaded => "unloaded",
            Gate::Textures => "textures",
            Gate::Pipelines => "pipelines",
        }
    }
    fn stage(self) -> &'static str {
        match self {
            Gate::Arrived => "Travelling",
            Gate::World => "Loading the world",
            Gate::Near => "Loading your surroundings",
            Gate::View | Gate::Lod0 => "Loading the view",
            Gate::Unloaded => "Leaving the old place behind",
            Gate::Ground => "Finding your feet",
            Gate::Textures => "Streaming textures",
            Gate::Pipelines => "Preparing shaders",
        }
    }
}

/// Curtain lifts so far this session (the bot's `waitreveal` step).
pub static REVEALS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The current transition (read by `floo::travel` to stand its own overlay down).
#[derive(Resource, Default)]
pub struct TransitView {
    pub phase: Phase,
    pub seq: u32,
    pub kind: TransitKind,
    pub dest: Vec3,
    pub label: String,
    /// The curtain's opacity (0..1).
    pub alpha: f32,
    since: f32,
    started: Option<Instant>,
    /// Seconds after `started` each gate first held (`GATES` order).
    gate_at: [Option<f32>; 9],
    gate_ok: [bool; 9],
    given_up: [bool; 9],
    /// Gates that have really held at least once this jump (a give-up doesn't count).
    passed: [bool; 9],
    /// Since when (seconds after `started`) the textures below plan have stayed within tolerance.
    tex_within_since: Option<f32>,
    /// texstream meshes still awaiting a texel density (logged at the reveal).
    densities_pending: usize,
    /// The last completed texstream demand pass seen: (pass number, entities, plan bytes).
    last_pass: (u64, usize, u64),
    covered_at: Option<f32>,
    acked_at: Option<f32>,
    released_at: Option<f32>,
    revealed_at: Option<f32>,
    /// The destination's world is the one streaming (always, except mid dungeon swap).
    dest_streaming: bool,
    pipelines_quiet: u32,
    focused_frames: u32,
    acked: bool,
    next_log: f32,
    progress: f32,
    // Measurement.
    covered_frames: u32,
    covered_worst_ms: f32,
    after: Vec<f32>,
    despawn_at_reveal: usize,
    despawn_max_after: usize,
    tex_mib_start: f32,
    tex_mib_reveal: f32,
    reveal_pending: usize,
    /// `Tiers::despawn_totals` at the start and at the reveal (what the unload cost).
    despawn_at_start: (u64, f64, u64, f64),
    despawn_until_reveal: (u64, f64, u64, f64),
    /// Entities spawned behind the curtain (sum of `Tiers::last_frame_entities`).
    covered_spawned: u64,
    /// Counts behind the gates (logs and the summary): wanted / loaded tiers, detail tiers within
    /// DETAIL_HOLD_M not complete, textures below their planned mip, LOD0s missing nearby.
    counts: (usize, usize, usize, usize, usize),
    pending_sample: String,
    near_pending_n: usize,
    /// Per gate: best "what's left" so far and when it was reached (stall detection).
    best: [Option<(f32, f32)>; 9],
    counts_at_reveal: (usize, usize, usize, usize, usize),
    /// The texture streamer's completed demand passes when the world camera came back on.
    cam_on_passes: Option<u64>,
    shots: u32,
    saved: Option<Saved>,
    /// Counted transitions (for the shot names).
    pub count: u32,
    /// Despawn rate to restore after the gentle window.
    gentle_until: Option<f32>,
    /// This module set `Playable(false)`.
    input_held: bool,
    /// Warm tiers dropped behind the curtain.
    warm_dropped: usize,
    /// Share of the covered budgets in use (see `curtain`).
    pace: f32,
    /// A travel request's destination (Floo map selection) and when, until the jump starts.
    pub prefetch: Option<(Vec3, f32)>,
    /// The dungeon world a door request is prefetching, until the jump starts or is refused.
    dungeon_prefetch: Option<String>,
    /// An "already travelling" refusal: cancel at this time unless a jump starts first.
    busy_cancel: Option<f32>,
    /// The local `Transit::seq` when the pending request was made: only a jump with another seq is
    /// that request's own (headless G42 run: a request refused during a `/tp` saw the `/tp`'s own
    /// active transit and was taken as accepted, so its prefetch was never released).
    request_seq: Option<u32>,
    /// A cancelled prefetch (refused request, failed jump, or one that never started): warm tiers
    /// of regions around this point are dropped until the time given (render-104: the refused
    /// destination's tiers sat in the warm LRU, textures resident, for a place never visited).
    pub purge: Option<(Vec3, f32)>,
    /// The world camera is off behind the curtain (and who had the default-UI marker).
    camera_off: bool,
    took_default_ui: Option<Entity>,
    /// This jump swaps worlds (a dungeon / Room of Requirement door, an exit, a server move between
    /// worlds): the drawable gates apply (`TransitSettings::wait_drawable`). Carried over to a jump
    /// that supersedes it behind the same curtain (`/dungeon send`: Dungeon, then its arrival).
    world_swap: bool,
    /// A world swap of this jump was seen in progress (its destination only streams after it).
    swap_seen: bool,
    /// The destination is a separate world (a cave, Azkaban, the Room of Requirement).
    dest_separate: bool,
    /// Frames in a row the destination has been drawn complete with nothing compiling.
    drawable_frames: u32,
    /// Seconds after `started` the destination first counted as drawable (logged at the reveal).
    drawable_at: Option<f32>,
    /// Exposure readbacks (stops, pre-clamp meter EV) taken while the destination counted as
    /// drawable, and the readback sequence last seen.
    ae_samples: Vec<(f32, Option<f32>)>,
    ae_seq: u32,
    /// The separate-world prewarm turned the camera on (latched for the jump: the swap's last
    /// frames flicker `dest_streaming`, which toggled the camera off for a frame).
    prewarm_on: bool,
    /// Arrival pass: the server released us more than [`ARRIVAL_MOVED_M`] from `dest`; `dest` moved
    /// to the released feet and the near / ground gates started over there.
    rearrived: bool,
    /// Arrival pass: the curtain waits on the released spot (`pin_predicted` holds the predicted
    /// body where the server's stands meanwhile).
    pub(crate) feet_wait: bool,
    /// Transit hardening: since when (seconds after `started`) this world-swap jump has been
    /// arrived in the world we already render with no swap running.
    same_world_since: Option<f32>,
    /// Transit hardening: the fail-safe dropped this curtain.
    pub(crate) failsafe: bool,
}

impl TransitView {
    /// The curtain is (partly) up: other overlays (Floo's own) stand down.
    pub fn owns_screen(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// The world camera is off behind the curtain: nothing 3D is on screen.
    pub fn world_dark(&self) -> bool {
        self.camera_off
    }

    /// Collision dungeon-1: a fall guard rescue's curtain is a plain black fade (no loading art,
    /// label, stage line, bar or spinner): a step back onto the last footing is no journey.
    pub fn plain(&self) -> bool {
        self.kind == TransitKind::Rescue
    }

    fn t(&self) -> f32 {
        self.started.map_or(0.0, |s| s.elapsed().as_secs_f32())
    }
}

/// Settings changed while the curtain is down (restored at the reveal).
#[derive(Clone, Debug)]
struct Saved {
    despawns: usize,
    max_loading: usize,
    tex: crate::texstream::TexStreamSettings,
}

/// The server refused a travel request, or an accepted jump failed: `shared::net::travel_refusal`,
/// written by `net::receive_notices`.
#[derive(Message, Clone, Copy, Debug)]
pub struct TravelRefused(pub shared::net::TravelRefusal);

/// An "already travelling" refusal cancels the pending prefetch only if no jump of ours starts
/// within this (a duplicate of the accepted request is answered before its `Transit` replicates).
const BUSY_GRACE_S: f32 = 2.0;

/// How long [`purge_cancelled_prefetch`] keeps dropping the cancelled destination's warm tiers: the
/// streamer unloads them over a few frames (time-sliced despawns), each going warm on the way.
const PURGE_S: f32 = 6.0;
/// Regions within this of the cancelled point are purged (the streamer's prefetch reach, 40 m, plus margin).
const PURGE_M: f32 = 60.0;

pub struct TransitPlugin {
    pub headless: bool,
}

impl Plugin for TransitPlugin {
    fn build(&self, app: &mut App) {
        let settings = TransitSettings::default();
        if !settings.enabled {
            info!("transit: OPENHL_TRANSIT=0 (no curtain, hold or pins; timings still logged)");
        }
        app.insert_resource(settings)
            .init_resource::<TransitView>()
            .init_resource::<PivotOverride>()
            .init_resource::<StreamOverride>()
            .add_message::<crate::floo::travel::FlooTravelRequest>()
            .add_message::<crate::dungeons::markers::DungeonEnterInput>()
            .add_message::<TravelRefused>()
            .add_systems(Update, (prefetch_requests, watch, gates, failsafe, curtain, measure).chain().before(crate::world::tier::TierSystems))
            .add_systems(Update, purge_cancelled_prefetch.after(prefetch_requests))
            .add_systems(
                FixedPostUpdate,
                pin_predicted.after(PhysicsSystems::Last).before(PredictionSystems::UpdateHistory).run_if(|s: Res<TransitSettings>| s.enabled),
            );
        if !self.headless {
            app.add_systems(Startup, build_curtain).add_systems(Update, draw_curtain.after(curtain));
        }
        watchdog::install(app);
    }
}

/// Logs where the main / render threads were when a frame stalls for seconds (the 27.9 s frame
/// that disconnected a client after a long jump, docs/design/transitions.md §2): schedule-level
/// markers, a watcher thread, one line per stall. `OPENHL_STALL_WATCH=0` turns it off.
///
/// Inside a fixed tick the marks go down to avian's steps, and each line says whether the tick
/// was a regular one or a lightyear rollback replay (`FixedMain` run from PreUpdate) and how many
/// ticks the stalled frame had run: the 19 s "fixed tick" stall of `transit-5` run A happened while
/// the client stood idle, with nothing streaming and no rollbacks in the preceding stats.
pub(crate) mod watchdog {
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

    use avian3d::schedule::{PhysicsSchedule, PhysicsStepSystems, PhysicsSystems};
    use bevy::{
        app::RunFixedMainLoopSystems,
        prelude::*,
        render::{ExtractSchedule, Render, RenderApp, RenderSystems},
    };

    static FRAME: AtomicU64 = AtomicU64::new(0);
    static MAIN: AtomicU8 = AtomicU8::new(0);
    static RENDER: AtomicU8 = AtomicU8::new(0);
    /// Fixed ticks started this frame / by the last finished frame.
    static TICKS: AtomicU32 = AtomicU32::new(0);
    static TICKS_LAST: AtomicU32 = AtomicU32::new(0);
    /// Inside the regular fixed main loop (false during a tick = a rollback replay).
    static IN_LOOP: AtomicBool = AtomicBool::new(false);
    const MAIN_NAMES: [&str; 20] = [
        "?",
        "First",
        "PreUpdate",
        "fixed loop",
        "Update",
        "PostUpdate",
        "Last (or waiting for the render thread to hand the render world back)",
        "fixed tick (FixedFirst)",
        "fixed tick done",
        "fixed tick: FixedPreUpdate (net input)",
        "fixed tick: FixedUpdate (movement logic)",
        "fixed tick: FixedPostUpdate before physics",
        "fixed tick: physics prepare / step start",
        "fixed tick: physics broad phase",
        "fixed tick: physics narrow phase",
        "fixed tick: physics solver",
        "fixed tick: physics sleeping / finalize",
        "fixed tick: physics writeback",
        "fixed tick: after physics (prediction history, locomotion, pins)",
        "extract (render world back on the main thread; copying into it)",
    ];
    /// Where the render thread is: the name at `N` is what runs after mark `N`
    /// (`Render` schedule sets in order; render-129: the 20-26 s cold-load stalls only said
    /// "prepare / queue", which spanned five sets).
    const RENDER_NAMES: [&str; 11] = [
        "?",
        "extract commands",
        "prepare assets (mesh / image uploads)",
        "prepare meshes / create views / specialize / prepare views",
        "queue",
        "phase sort",
        "prepare: resources (batching, instance + phase buffers, flush)",
        "prepare: bind groups",
        "render: pipeline queue + graph (encode + submit)",
        "cleanup",
        "post cleanup (idle)",
    ];

    fn mark<const P: u8>() {
        MAIN.store(P, Relaxed);
    }

    fn rmark<const P: u8>() {
        RENDER.store(P, Relaxed);
    }

    fn frame_done() {
        TICKS_LAST.store(TICKS.swap(0, Relaxed), Relaxed);
        FRAME.fetch_add(1, Relaxed);
        MAIN.store(6, Relaxed);
    }

    fn tick_start() {
        TICKS.fetch_add(1, Relaxed);
        MAIN.store(7, Relaxed);
    }

    fn where_main() -> String {
        let m = MAIN.load(Relaxed);
        let name = MAIN_NAMES[m as usize % MAIN_NAMES.len()];
        if (7..=18).contains(&m) && m != 8 {
            let kind = if IN_LOOP.load(Relaxed) { "regular" } else { "rollback replay" };
            format!("{name} [{kind}, tick {} of this frame]", TICKS.load(Relaxed))
        } else {
            name.to_string()
        }
    }

    /// Where both threads are, for the safety watchdog's exit line (render-132: its "stopped
    /// drawing frames for 20 s" said nothing about where).
    pub(crate) fn where_threads() -> String {
        format!("main thread last entered {}, render thread last entered {}", where_main(), RENDER_NAMES[RENDER.load(Relaxed) as usize % RENDER_NAMES.len()])
    }

    /// Milliseconds (since the process's first watcher tick) at which either thread's mark, or
    /// the frame counter, last changed: the watcher samples every 250 ms.
    static LAST_MOVE_MS: AtomicU64 = AtomicU64::new(0);
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

    fn epoch_ms() -> u64 {
        EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
    }

    /// Seconds since the main or render thread last moved to another schedule set (or a frame
    /// finished), at the watcher's 250 ms grain. A stalled frame whose threads keep moving is
    /// slow, not hung; `f32::INFINITY` when the watcher is off (`OPENHL_STALL_WATCH=0`).
    pub(crate) fn progress_age_s() -> f32 {
        if EPOCH.get().is_none() {
            return f32::INFINITY;
        }
        epoch_ms().saturating_sub(LAST_MOVE_MS.load(Relaxed)) as f32 / 1000.0
    }

    /// What the driver / prepare probe know, appended to every stall line (render-132: six stalls
    /// said "0 tier exports running" and nothing about the driver being 7160 of 6804 MiB).
    fn gpu_state() -> String {
        // render-139: plus the pipeline compiles in flight, to match a stall to a first-use compile.
        format!(
            "driver {}, last prepare {} ms; {}",
            crate::render::vram::driver_view_text(),
            crate::render::vram::PREPARE_LAST_MS.load(Relaxed),
            bevy::render::render_resource::openhl_pipelines::status()
        )
    }

    pub fn install(app: &mut App) {
        if std::env::var("OPENHL_STALL_WATCH").is_ok_and(|v| v == "0") {
            return;
        }
        app.add_systems(First, mark::<1>)
            .add_systems(PreUpdate, mark::<2>)
            .add_systems(RunFixedMainLoop, mark::<3>)
            .add_systems(RunFixedMainLoop, (|| IN_LOOP.store(true, Relaxed)).in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop))
            .add_systems(RunFixedMainLoop, (|| IN_LOOP.store(false, Relaxed)).in_set(RunFixedMainLoopSystems::AfterFixedMainLoop))
            .add_systems(FixedFirst, tick_start)
            .add_systems(FixedPreUpdate, mark::<9>)
            .add_systems(FixedUpdate, mark::<10>)
            .add_systems(
                FixedPostUpdate,
                (
                    mark::<11>.before(PhysicsSystems::First),
                    mark::<12>.after(PhysicsSystems::First).before(PhysicsSystems::Prepare),
                    mark::<17>.after(PhysicsSystems::StepSimulation).before(PhysicsSystems::Writeback),
                    mark::<18>.after(PhysicsSystems::Last),
                ),
            )
            .add_systems(
                PhysicsSchedule,
                (
                    mark::<13>.after(PhysicsStepSystems::First).before(PhysicsStepSystems::BroadPhase),
                    mark::<14>.after(PhysicsStepSystems::BroadPhase).before(PhysicsStepSystems::NarrowPhase),
                    mark::<15>.after(PhysicsStepSystems::NarrowPhase).before(PhysicsStepSystems::Solver),
                    mark::<16>.after(PhysicsStepSystems::Solver).before(PhysicsStepSystems::Sleeping),
                ),
            )
            .add_systems(FixedLast, mark::<8>)
            .add_systems(Update, mark::<4>)
            .add_systems(PostUpdate, mark::<5>)
            .add_systems(Last, frame_done);
        if let Some(r) = app.get_sub_app_mut(RenderApp) {
            use RenderSystems as R;
            // Pipelined: extract runs on the main thread once the render thread hands the render
            // world back, so it is a main-thread mark.
            r.add_systems(ExtractSchedule, mark::<19>);
            r.add_systems(
                Render,
                (
                    rmark::<1>.in_set(R::ExtractCommands),
                    rmark::<2>.after(R::ExtractCommands).before(R::PrepareAssets),
                    rmark::<3>.after(R::PrepareAssets).before(R::PrepareMeshes),
                    rmark::<4>.after(R::PrepareViews).before(R::Queue),
                    rmark::<5>.after(R::Queue).before(R::PhaseSort),
                    rmark::<6>.after(R::PhaseSort).before(R::Prepare),
                    rmark::<7>.after(R::PrepareResourcesFlush).before(R::PrepareBindGroups),
                    rmark::<8>.after(R::Prepare).before(R::Render),
                    rmark::<9>.after(R::Render).before(R::Cleanup),
                    rmark::<10>.after(R::Cleanup).before(R::PostCleanup),
                ),
            );
        }
        let _ = std::thread::Builder::new().name("stall-watch".into()).spawn(|| {
            let (mut last, mut since, mut reported) = (FRAME.load(Relaxed), std::time::Instant::now(), false);
            // Where the two threads went during a stall: (main, render, seconds in), one entry per change.
            let mut path: Vec<(u8, u8, f32)> = vec![];
            let exports = || crate::world::direct::EXPORTS_IN_FLIGHT.load(Relaxed);
            let mut marks = (MAIN.load(Relaxed), RENDER.load(Relaxed));
            LAST_MOVE_MS.store(epoch_ms(), Relaxed);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let f = FRAME.load(Relaxed);
                let now_marks = (MAIN.load(Relaxed), RENDER.load(Relaxed));
                if f != last || now_marks != marks {
                    marks = now_marks;
                    LAST_MOVE_MS.store(epoch_ms(), Relaxed);
                }
                if f != last {
                    if reported {
                        let trail = path
                            .iter()
                            .map(|&(m, r, t)| format!("{t:.1}s: main {} / render {}", MAIN_NAMES[m as usize % MAIN_NAMES.len()], RENDER_NAMES[r as usize % RENDER_NAMES.len()]))
                            .collect::<Vec<_>>()
                            .join(" -> ");
                        warn!(
                            "stall: the main thread resumed after {:.1} s ({} fixed ticks ran in that frame; {} tier exports running now; {}) | path: {trail}",
                            since.elapsed().as_secs_f32(),
                            TICKS_LAST.load(Relaxed),
                            exports(),
                            gpu_state()
                        );
                    }
                    (last, since, reported) = (f, std::time::Instant::now(), false);
                    path.clear();
                } else if !reported && since.elapsed().as_secs_f32() > 2.0 {
                    reported = true;
                    path.push((MAIN.load(Relaxed), RENDER.load(Relaxed), since.elapsed().as_secs_f32()));
                    warn!(
                        "stall: no frame for {:.1} s — main thread last entered {}, render thread last entered {}; {} tier exports running; {}",
                        since.elapsed().as_secs_f32(),
                        where_main(),
                        RENDER_NAMES[RENDER.load(Relaxed) as usize % RENDER_NAMES.len()],
                        exports(),
                        gpu_state()
                    );
                } else if reported {
                    if path.last().is_none_or(|&(m, r, _)| (m, r) != now_marks) && path.len() < 32 {
                        path.push((now_marks.0, now_marks.1, since.elapsed().as_secs_f32()));
                    }
                }
            }
        });
    }
}

/// Starts / follows / ends transitions from the replicated [`Transit`] on our player.
fn watch(
    mut commands: Commands,
    time: Res<Time<Real>>,
    settings: Res<TransitSettings>,
    mut view: ResMut<TransitView>,
    texstream: Option<Res<crate::texstream::TexStream>>,
    floo: Option<Res<crate::floo::travel::TravelOverlay>>,
    mut players: Query<(&Transit, Option<&mut PlayerInput>), With<LocalPlayer>>,
    foci: Query<Entity, With<TransitFocus>>,
) {
    let Ok((t, input)) = players.single_mut() else { return };
    let now = time.elapsed_secs();
    if t.active && t.seq != view.seq {
        // A new jump (also one arriving while the previous one is still covered or fading in:
        // the curtain stays where it is and the gates start over for the new destination).
        if view.started.is_some() {
            let after = view.revealed_at.map_or(0.0, |r| view.t() - r);
            log_summary(&view, after, texstream.as_ref().map_or(0.0, |t| t.stats.committed_bytes as f32 / 1048576.0));
        }
        let count = view.count + 1;
        let phase = match view.phase {
            _ if !settings.enabled => Phase::Held,
            Phase::Held => Phase::Held,
            Phase::Covering | Phase::Revealing => Phase::Covering,
            _ if t.kind == TransitKind::Floo => Phase::Departing,
            _ => Phase::Covering,
        };
        let (alpha, input_held, gentle_until, camera_off, took_default_ui) = (view.alpha, view.input_held, view.gentle_until, view.camera_off, view.took_default_ui);
        // A world swap still behind the curtain stays one (the superseding jump is its arrival).
        let carried = view.world_swap && view.phase != Phase::Idle && view.revealed_at.is_none();
        let world_swap = carried || t.kind == TransitKind::Dungeon;
        let swap_seen = carried && view.swap_seen;
        let saved = view.saved.take();
        *view = TransitView {
            phase,
            seq: t.seq,
            kind: t.kind,
            dest: t.dest,
            alpha,
            since: now,
            started: Some(Instant::now()),
            covered_at: (phase == Phase::Held && settings.enabled).then_some(0.0),
            tex_mib_start: texstream.as_ref().map_or(0.0, |t| t.stats.committed_bytes as f32 / 1048576.0),
            count,
            next_log: now + 3.0,
            saved,
            input_held,
            gentle_until,
            camera_off,
            took_default_ui,
            world_swap,
            swap_seen,
            ..default()
        };
        info!("transit #{}: {:?} to ({:.1}, {:.1}, {:.1}) from ({:.1}, {:.1}, {:.1}){}", t.seq, t.kind, t.dest.x, t.dest.y, t.dest.z, t.pin.x, t.pin.y, t.pin.z, if settings.enabled { "" } else { " (OPENHL_TRANSIT=0)" });
        // Headless bots stream collision around a focus: the destination's, from now on.
        for f in &foci {
            commands.entity(f).despawn();
        }
        commands.spawn((Name::new("TransitFocus"), TransitFocus, CollisionFocus, Transform::from_translation(t.dest), GlobalTransform::from_translation(t.dest)));
    }
    if view.phase == Phase::Idle {
        return;
    }
    // The destination can still change (a second /tp while held).
    if t.active && t.seq == view.seq && t.dest.distance(view.dest) > 0.5 {
        view.dest = t.dest;
        for f in &foci {
            commands.entity(f).insert(Transform::from_translation(t.dest));
        }
    }
    if view.label.is_empty() || matches!(view.kind, TransitKind::Floo | TransitKind::Dungeon) {
        view.label = match view.kind {
            TransitKind::Floo | TransitKind::Dungeon => floo.as_ref().filter(|o| !o.label.is_empty()).map_or_else(
                || if view.kind == TransitKind::Floo { "Travelling by Floo".into() } else { "Travelling".into() },
                |o| format!("Travelling to {}", o.label),
            ),
            TransitKind::Teleport => "Travelling".into(),
            TransitKind::Respawn => "Waking up in the Hospital Wing".into(),
            TransitKind::Curfew => "Escorted back to your common room".into(),
            // A plain fade (`TransitView::plain`): nothing is written on it.
            TransitKind::Rescue => String::new(),
        };
    }
    // No input while the curtain is down (the camera / bots wait on `Playable`; what they last
    // wrote must not keep the body running once it is released).
    if settings.enabled
        && matches!(view.phase, Phase::Covering | Phase::Held | Phase::Departing)
        && let Some(mut input) = input
    {
        // (`neutral` keeps the broom / mount press counters: zeroing one would read as a press.)
        let still = input.neutral();
        if *input != still {
            *input = PlayerInput { seq: input.seq.wrapping_add(1), ..still };
        }
    }
    if view.released_at.is_none() && view.seq == t.seq && !t.active {
        view.released_at = Some(view.t());
    }
}

/// A gate whose "what's left" hasn't improved for this long is treated as unattainable.
const STALL_S: f32 = 10.0;
/// Why a gate stopped holding without being met.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GaveUp {
    /// Its "what's left" stopped improving for `STALL_S`.
    Stalled,
    /// The safety cap (`settle_timeout_s`).
    Cap,
    /// A world-swap jump's drawable gate at its own cap (`TransitSettings::drawable_cap_s`).
    DrawableCap,
}

/// One frame of gate bookkeeping (`gates`): stall tracking, then whether each gate holds. Returns
/// each gate's ok and, for a gate that gave up this frame, why.
///
/// A give-up latches: once a gate has given up it counts as ok for the rest of the jump (unless it
/// later holds for real, which is also ok). Before render-136 it only counted on the frame it gave
/// up — after that `gate_at` was set, so its stall tracking reset every frame and `ok` (which never
/// read `given_up`) went false again: a LOD0 give-up at 10 s held the curtain to the 180 s cap.
///
/// `long`: gates that never stall-give-up (a world swap's drawable gates: one big tier or one slow
/// pipeline looks "not improving" while it is simply working); they give up only once `tt` passes
/// `long_cap_s`, or at the safety cap.
fn step_gates(
    state: &[bool; 9],
    metric: &[f32; 9],
    tt: f32,
    give_up: bool,
    long: &[bool; 9],
    long_cap_s: f32,
    gate_at: &mut [Option<f32>; 9],
    given_up: &mut [bool; 9],
    best: &mut [Option<(f32, f32)>; 9],
) -> ([bool; 9], [Option<GaveUp>; 9]) {
    let mut stalled = [false; 9];
    for g in GATES {
        let i = g as usize;
        // (Keyed on the give-up, not `gate_at`: a gate that held and then went back — textures
        // dropping below plan again — is tracked too, rather than waiting for the cap.)
        if state[i] || matches!(g, Gate::Arrived | Gate::World) || given_up[i] {
            best[i] = None;
            continue;
        }
        if long[i] {
            best[i] = None;
            stalled[i] = tt > long_cap_s;
            continue;
        }
        let m = metric[i];
        if m.is_nan() {
            best[i] = None;
            continue;
        }
        match best[i] {
            Some((b, _)) if m >= b - 1e-6 => {}
            _ => best[i] = Some((m, tt)),
        }
        stalled[i] = best[i].is_some_and(|(_, since)| tt - since > STALL_S);
    }
    let mut oks = [false; 9];
    let mut gave_up = [None; 9];
    for g in GATES {
        let i = g as usize;
        // Arrival / world are one-way; the rest give up when stalled, or after the safety cap, and
        // a give-up stays given up.
        let one_way = gate_at[i].is_some() && matches!(g, Gate::Arrived | Gate::World);
        let gives_up = !state[i] && !given_up[i] && !one_way && i > Gate::World as usize && (give_up || stalled[i]);
        if gives_up {
            given_up[i] = true;
            gave_up[i] = Some(match (stalled[i] && !give_up, long[i]) {
                (true, true) => GaveUp::DrawableCap,
                (true, false) => GaveUp::Stalled,
                _ => GaveUp::Cap,
            });
        }
        let ok = state[i] || given_up[i] || one_way;
        if ok && gate_at[i].is_none() {
            gate_at[i] = Some(tt);
        }
        oks[i] = ok;
    }
    (oks, gave_up)
}

/// A near / view give-up still not met this long after counts as stuck: the world camera comes
/// back on so the texture / pipeline gates can finish (see `curtain`).
const GIVEN_UP_CAMERA_S: f32 = 20.0;
/// The texture gate's last few: within tolerance (but above 2 below plan) this long before it holds.
const TEXTURES_TAIL_S: f32 = 3.0;
/// texstream meshes still awaiting a texel density that still count as "plan complete" (a scene
/// that keeps streaming in nearby never quite empties the queue; see `gates`).
const DENSITIES_PENDING_OK: usize = 16;
/// Consecutive texstream passes count as "the same scene" when the entity count and the plan each
/// moved by at most this fraction, or the absolute floors below (see `gates`).
const PASS_STEADY_REL: f64 = 0.03;
const PASS_STEADY_ENTITIES: f64 = 100.0;
const PASS_STEADY_MIB: f64 = 32.0;

/// How long a request's prefetch stands without the server starting the jump (a refused request).
const PREFETCH_S: f32 = 15.0;

/// Prefetch at the request (HL's hard-load location): a Floo map selection streams the chosen
/// fireplace's surroundings in detail alongside the current ones (`StreamOverride::prefetch`), a
/// dungeon door materialises the dungeon's world on disk (`world::direct::prefetch_dungeon`) —
/// both before the server has even answered, so the curtain has less left to wait for.
/// `OPENHL_KO_PREFETCH=0`: A/B only, no hospital-wing prefetch while knocked out.
fn ko_prefetch_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_KO_PREFETCH").map_or(true, |v| v != "0"))
}

fn prefetch_requests(
    time: Res<Time<Real>>,
    mut view: ResMut<TransitView>,
    mut floo: MessageReader<crate::floo::travel::FlooTravelRequest>,
    mut doors: MessageReader<crate::dungeons::markers::DungeonEnterInput>,
    mut refused: MessageReader<TravelRefused>,
    points: Option<Res<crate::floo::FlooPoints>>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    me: Query<(&shared::combat::CombatState, Option<&PlayerWorld>, Option<&Transit>, &Position), With<LocalPlayer>>,
) {
    let now = time.elapsed_secs();
    let seq_now = me.single().ok().and_then(|(_, _, t, _)| t.map(|t| t.seq)).unwrap_or(0);
    // Knocked out: the server respawns us in the hospital wing when the KO ends
    // (`shared::combat::KO_SECS`), so its surroundings load during the KO itself — the KO is the
    // head start (HL plays its own wait while a destination streams). Overland only (a dungeon KO
    // swaps worlds first), and not when we are already there.
    if let (Some(tl), Ok((st, world, t, pos))) = (timeline.as_ref(), me.single())
        && ko_prefetch_enabled()
        && st.knocked_out(tl.tick().0)
        && !t.is_some_and(|t| t.active)
        && !matches!(world, Some(PlayerWorld::Dungeon(_)))
        && pos.0.distance(shared::combat::INFIRMARY_FEET) > 60.0
        && view.prefetch.is_none_or(|(p, at)| p != shared::combat::INFIRMARY_FEET || now - at > 2.0)
    {
        if view.prefetch.is_none() {
            info!("transit: knocked out; prefetching the hospital wing");
        }
        view.prefetch = Some((shared::combat::INFIRMARY_FEET, now));
    }
    for crate::floo::travel::FlooTravelRequest(name) in floo.read() {
        if let Some(p) = points.as_ref().and_then(|pts| pts.0.iter().find(|p| &p.name == name)) {
            info!("transit: prefetching the {name} destination ({:.1}, {:.1}, {:.1})", p.pos.x, p.pos.y, p.pos.z);
            view.prefetch = Some((p.pos, now));
            view.request_seq = Some(seq_now);
        }
    }
    for crate::dungeons::markers::DungeonEnterInput(name) in doors.read() {
        if name.is_empty() || name == crate::dungeons::data::EXIT_TOKEN {
            continue;
        }
        let key = crate::dungeons::data::dungeon_world_key(name);
        info!("transit: prefetching dungeon world {key}");
        view.dungeon_prefetch = Some(key.clone());
        view.request_seq = Some(seq_now);
        bevy::tasks::AsyncComputeTaskPool::get()
            .spawn(async move {
                if let Err(e) = crate::world::direct::prefetch_dungeon(&key) {
                    warn!("transit: dungeon prefetch {key}: {e:#}");
                }
            })
            .detach();
    }
    use shared::net::TravelRefusal;
    // Refused (or failed): release what the request loaded for a place we aren't going to.
    let mut cancel = false;
    for TravelRefused(kind) in refused.read() {
        match kind {
            TravelRefusal::Refused => cancel = true,
            TravelRefusal::Busy => {
                view.busy_cancel.get_or_insert(now + BUSY_GRACE_S);
            }
            TravelRefusal::Aborted => {
                cancel = true;
                if !matches!(view.phase, Phase::Covering | Phase::Held) {
                    view.purge = Some((view.dest, now + PURGE_S));
                }
            }
        }
    }
    // An accepted request: a jump started since it was made streams the destination now (a
    // pending "already travelling" was the duplicate of it). A jump that was already running when
    // it was made (the reason for that refusal) is not its own.
    if let Ok((_, _, Some(t), _)) = me.single()
        && t.active
        && !cancel
        && view.request_seq.is_none_or(|s| s != t.seq)
    {
        view.request_seq = None;
        view.prefetch = None;
        view.dungeon_prefetch = None;
        view.busy_cancel = None;
    }
    if view.busy_cancel.is_some_and(|at| now >= at) {
        view.busy_cancel = None;
        cancel = true;
    }
    if cancel {
        if let Some((p, _)) = view.prefetch.take() {
            info!("transit: request refused; releasing the prefetch at ({:.1}, {:.1}, {:.1})", p.x, p.y, p.z);
            view.purge = Some((p, now + PURGE_S));
        }
        if let Some(key) = view.dungeon_prefetch.take() {
            info!("transit: request refused; releasing the {key} prefetch");
            bevy::tasks::AsyncComputeTaskPool::get().spawn(async move { crate::world::direct::forget_dungeon(&key) }).detach();
        }
    }
    // Never started (no answer within PREFETCH_S): the same release.
    if let Some((p, t)) = view.prefetch
        && now - t > PREFETCH_S
    {
        view.prefetch = None;
        view.purge = Some((p, now + PURGE_S));
    }
}

/// Regions of `regions` (key, stream bounds) within [`PURGE_M`] of `p`.
fn regions_near<'a>(regions: impl Iterator<Item = (&'a str, Option<(Vec3, Vec3)>)>, p: Vec3) -> std::collections::HashSet<String> {
    regions
        .filter(|(_, b)| b.is_some_and(|(lo, hi)| (p - p.clamp(lo, hi)).length() <= PURGE_M))
        .map(|(k, _)| k.to_owned())
        .collect()
}

/// Drops the warm tiers a cancelled prefetch left around its destination (see [`TransitView::purge`]).
/// Loaded tiers are untouched (the streamer unloads them by distance; they turn warm and are
/// dropped here on the next frames), and so is anything near where we actually are.
fn purge_cancelled_prefetch(
    time: Res<Time<Real>>,
    mut view: ResMut<TransitView>,
    stream: Option<Res<WorldStream>>,
    tiers: Option<ResMut<Tiers>>,
    me: Query<&Position, With<LocalPlayer>>,
) {
    let Some((p, until)) = view.purge else { return };
    if time.elapsed_secs() > until {
        view.purge = None;
        return;
    }
    let (Some(stream), Some(mut tiers)) = (stream, tiers) else { return };
    let mut near = regions_near(stream.regions.iter().map(|r| (r.key.as_str(), r.stream_bounds)), p);
    if let Ok(here) = me.single() {
        let mine = regions_near(stream.regions.iter().map(|r| (r.key.as_str(), r.stream_bounds)), here.0);
        near.retain(|k| !mine.contains(k));
    }
    let n = tiers.drop_warm_except(|k| !near.contains(&k.region));
    if n > 0 {
        info!("transit: dropped {n} warm tier(s) of the cancelled prefetch");
    }
}

/// The 2D camera that draws the curtain while the world camera is off.
#[derive(Component)]
struct CurtainCamera;

/// Marks the headless collision focus at the destination.
#[derive(Component)]
struct TransitFocus;

/// Checks the gates while held, answers the server, and drives the curtain's phases.
fn gates(
    time: Res<Time<Real>>,
    settings: Res<TransitSettings>,
    mut view: ResMut<TransitView>,
    stream: Option<Res<WorldStream>>,
    tiers: Option<Res<Tiers>>,
    mats: Option<Res<crate::hlmaterial::Progress>>,
    pipelines: Option<Res<crate::loadscreen::PipelinesWaiting>>,
    wc: Option<Res<WorldCollision>>,
    focus: Option<Res<StreamFocus>>,
    texstream: Option<Res<crate::texstream::TexStream>>,
    swap: (
        Option<Res<crate::dungeons::travel::CurrentWorld>>,
        Option<Res<crate::dungeons::travel::AwaitingWorld>>,
        Option<Res<crate::dungeons::travel::SwapTask>>,
        Option<Res<crate::dungeons::travel::StagedSwap>>,
    ),
    spatial: SpatialQuery,
    players: Query<(Entity, &Transit, Option<&PlayerWorld>, Option<&ConfirmedHistory<Position>>), With<LocalPlayer>>,
    mut links: Query<&mut MessageSender<TransitReady>, With<crate::net::NetClient>>,
    (foci, mut commands): (Query<Entity, With<TransitFocus>>, Commands),
    // Our own avatar's look still loading (its parts hidden; transit-10 jump 1 revealed a player
    // without hair or clothes, complete 5 s later): the textures gate waits for it too.
    // And the terrain-blend texture (terrain/vt.rs) rebuilt around the arrival: ground-hugging meshes
    // fade into its coarse ground colour, so stale data there drew transit-12 jump 7's plaza as a
    // flat slab for ~5 s after the reveal.
    (own_look, vt, park): (
        Query<&crate::appearance::AvatarVisual, With<crate::play::PlayerVisual>>,
        Option<Res<crate::terrain::vt::VtState>>,
        Option<Res<crate::world::lodpark::LodParkStats>>,
    ),
) {
    if view.phase != Phase::Held {
        bevy::post_process::auto_exposure::openhl_set_readback_period(0);
    }
    if view.phase == Phase::Idle {
        return;
    }
    let Ok((me, t, player_world, confirmed)) = players.single() else { return };
    let now = time.elapsed_secs();
    let tt = view.t();
    let arrived = t.seq != view.seq || !t.active || t.arrived;
    // Arrival pass: released (still behind the curtain) somewhere other than where the gates
    // looked: the server's landing, a placement, a return to the start. The released feet become
    // the destination (streaming focus, pivot, gates) and the near / ground gates start over there.
    if settings.enabled
        && settings.arrival_hold
        && !view.rearrived
        && view.seq == t.seq
        && !t.active
        && view.released_at.is_some()
        && view.revealed_at.is_none()
        && let Some(feet) = confirmed.and_then(|c| c.newest_present()).map(|(_, p)| p.0 - Vec3::Y * (shared::movement::FLOAT_HEIGHT + 0.05))
        && feet.distance(view.dest) > ARRIVAL_MOVED_M
    {
        info!(
            "transit #{}: released at ({:.1}, {:.1}, {:.1}), {:.1} m from the gated destination ({:.1}, {:.1}, {:.1}): waiting for the near set and ground there (OPENHL_ARRIVAL_HOLD=0: reveal now)",
            view.seq,
            feet.x,
            feet.y,
            feet.z,
            feet.distance(view.dest),
            view.dest.x,
            view.dest.y,
            view.dest.z
        );
        view.rearrived = true;
        view.dest = feet;
        view.focused_frames = 0;
        for g in [Gate::Near, Gate::Ground] {
            let i = g as usize;
            view.gate_at[i] = None;
            view.given_up[i] = false;
            view.best[i] = None;
        }
        for f in &foci {
            commands.entity(f).insert((Transform::from_translation(feet), GlobalTransform::from_translation(feet)));
        }
    }
    // A dungeon door swaps the whole streamed world (`dungeons::travel`): the destination is
    // being streamed only once the server has moved us into its world, the client's world matches
    // it and that swap has finished starting (no build task, no world still awaiting its set).
    let (current, awaiting, task, staged) = &swap;
    // (Headless bots have no dungeon streamer: their world is the server's collision.)
    let same = current.is_none() || matches!(
        (current.as_deref(), player_world),
        (Some(crate::dungeons::travel::CurrentWorld::Overland), Some(PlayerWorld::Overland)) | (Some(crate::dungeons::travel::CurrentWorld::Dungeon(_)), Some(PlayerWorld::Dungeon(_)))
    );
    let swap_busy = task.is_some() || staged.as_ref().is_some_and(|s| s.active()) || awaiting.as_ref().is_some_and(|a| a.pending());
    let drawable_mode = settings.wait_drawable && current.is_some();
    if drawable_mode && swap_busy && !view.swap_seen {
        view.swap_seen = true;
        if !view.world_swap {
            view.world_swap = true;
            info!("transit #{}: a world swap behind this curtain: waiting until the destination is drawable (cap {:.0} s)", view.seq, settings.drawable_cap_s);
        }
    }
    view.dest_separate = matches!(current.as_deref(), Some(crate::dungeons::travel::CurrentWorld::Dungeon(_)));
    // Transit hardening (RC60): a world-swap jump (a Dungeon kind, or carried from one) that has
    // arrived in the world we already render, with no swap running or pending, would wait for a
    // swap that never comes (the World gate never holds and never gives up: "waiting for world" for
    // 1,478 s, and every later jump behind the same curtain inherited it). After a short grace (the
    // server's world change replicates with the arrival) it goes on as an in-world teleport; a swap
    // that does start later makes it a world swap again (above).
    if settings.same_world_degrade && drawable_mode && view.world_swap && !view.swap_seen && arrived && same && !swap_busy {
        let since = *view.same_world_since.get_or_insert(tt);
        if tt - since >= SAME_WORLD_GRACE_S {
            view.world_swap = false;
            view.same_world_since = None;
            info!(
                "transit #{}: a {:?} jump marked as a world swap arrived in the world we already render ({:?}) and no swap ran for {SAME_WORLD_GRACE_S:.0} s; going on as an in-world teleport (OPENHL_TRANSIT_SAME_WORLD_DEGRADE=0: wait for the swap)",
                view.seq,
                view.kind,
                player_world
            );
        }
    } else {
        view.same_world_since = None;
    }
    let drawable_wait = drawable_mode && view.world_swap;
    view.dest_streaming = if drawable_wait {
        // Every kind of world-swap jump (a `/dungeon send` arrives as a Teleport): the destination
        // streams only once a swap has run and finished and the client's world is the server's.
        // (A Dungeon jump with no swap at all, e.g. the server's world already ours, still goes on
        // once arrived: `swap_seen` is not needed then.)
        (view.swap_seen || (view.kind == TransitKind::Dungeon && arrived)) && same && !swap_busy
    } else {
        // One path: `dungeons::travel::run_swap` releases the source world (its own `StreamHold`)
        // and only then loads the destination; the curtain covers all of it and focuses the
        // destination once that world streams.
        view.kind != TransitKind::Dungeon || (arrived && same && !swap_busy)
    };
    let since_arrival = view.gate_at[Gate::Arrived as usize].map_or(0.0, |a| tt - a);
    let give_up = since_arrival > settings.settle_timeout_s;
    // The streamer measures from the destination (a few passes, so `dist` is fresh) — before
    // that, "the near set is in" would describe where we came from.
    let focused = stream.is_none() || focus.as_ref().is_some_and(|f| f.pos.distance(view.dest) < 2.0);
    view.focused_frames = if focused { view.focused_frames.saturating_add(1) } else { 0 };
    // A dungeon swap streams a new world: its own initial set, around the destination.
    let world = view.focused_frames >= FOCUSED_FRAMES && view.dest_streaming && stream.as_ref().is_none_or(|s| s.initial_ready);
    let (near, view_set) = match (&stream, &tiers) {
        (Some(ws), Some(tiers)) if world => {
            let n = crate::loadscreen::near_pending(ws, tiers, NEAR_M, false);
            view.near_pending_n = n.len();
            let tier_in = |r: &crate::world::stream::RegionState, k: TierKind, complete: bool| {
                tiers.get(&TierKey { region: r.key.clone(), tier: k }).is_some_and(|t| t.phase == crate::world::tier::TierPhase::Failed || (t.is_ready() && (!complete || t.is_complete())))
            };
            let (mut wanted, mut loaded, mut detail_pending, mut pending) = (0, 0, 0, vec![]);
            for r in &ws.regions {
                let Some(w) = r.want else { continue };
                wanted += 1;
                let ok = match w {
                    // Near detail (and always-loaded shells / globals): complete. Far detail: itself
                    // or its proxy (HLOD) drawn.
                    TierKind::Detail if r.dist <= DETAIL_HOLD_M || r.always => tier_in(r, TierKind::Detail, true),
                    TierKind::Detail => tier_in(r, TierKind::Detail, false) || (r.proxy.is_some() && tier_in(r, TierKind::Proxy, false)),
                    TierKind::Proxy => tier_in(r, TierKind::Proxy, false),
                };
                if ok {
                    loaded += 1;
                } else {
                    if w == TierKind::Detail && r.dist <= DETAIL_HOLD_M {
                        detail_pending += 1;
                    }
                    pending.push(r.key.as_str());
                }
            }
            view.reveal_pending = pending.len();
            view.counts.0 = wanted;
            view.counts.1 = loaded;
            view.counts.2 = detail_pending;
            view.pending_sample = pending.iter().take(6).map(|k| k.to_string()).collect::<Vec<_>>().join(", ");
            (n.is_empty(), pending.is_empty())
        }
        (None, _) => (true, true),
        _ => (false, false),
    };
    // LOD0 resident for what's near the destination (what the camera sees up close).
    let lod0_missing = tiers.as_ref().map_or(0, |t| t.lod0_missing_near(view.dest));
    view.counts.4 = lod0_missing;
    let lod0 = world && lod0_missing == 0;
    // Ground the prediction collides with (not the client-only door leaves).
    let ground = arrived
        && wc.as_ref().is_none_or(|wc| wc.ground_ready(view.dest))
        && (stream.is_none() || spatial.cast_ray(view.dest + Vec3::Y * 2.0, Dir3::NEG_Y, 12.0, true, &SpatialQueryFilter::from_mask(LayerMask(!CLIENT_ONLY_LAYER)).with_excluded_entities([me])).is_some());
    // Textures at their on-screen mip (HL waits for texture streaming only behind its curtain):
    // the world camera is back on at the destination, the streamer has finished two demand
    // passes from there, and (almost) nothing is resident coarser than its plan — not the 64 px
    // tails every texture starts with.
    let (passes, below, n_tex) = texstream.as_ref().map_or((u64::MAX, 0, 0), |t| (t.stats.passes, t.stats.below_plan, t.stats.textures));
    // Meshes whose texel density is still being computed add no demand: the plan is incomplete
    // (transit-15: plan 446-502 MiB before the reveal, 1694-1866 MiB 1-4 s after, the jump-7 plaza
    // sharpening in between). The two passes count only from when none are pending.
    let densities_pending = texstream.as_ref().map_or(0, |t| t.densities_pending());
    view.densities_pending = densities_pending;
    // A scene still growing between passes: transit-17 saw ~1,450 more textured meshes counted by
    // one pass than by the one before (same eye / focal), doubling the plan (~850 -> ~1750 MiB);
    // when that pass finished just after the reveal, the plaza was flat for ~4 s. So the two passes
    // only count once consecutive passes agree on the entity count and the plan.
    let mut grew = false;
    if let Some(t) = texstream.as_ref()
        && t.stats.passes != view.last_pass.0
    {
        let (ents, plan) = (t.stats.pass_entities, t.stats.plan_bytes);
        let (pe, pp) = (view.last_pass.1, view.last_pass.2);
        let changed = |a: f64, b: f64, rel: f64, abs: f64| (a - b).abs() > (b * rel).max(abs);
        grew = view.last_pass.0 != 0
            && (changed(ents as f64, pe as f64, PASS_STEADY_REL, PASS_STEADY_ENTITIES) || changed(plan as f64, pp as f64, PASS_STEADY_REL, PASS_STEADY_MIB * 1048576.0));
        view.last_pass = (t.stats.passes, ents, plan);
    }
    if view.camera_off || !world {
        view.cam_on_passes = None;
    } else if view.cam_on_passes.is_none() || densities_pending > DENSITIES_PENDING_OK || grew {
        view.cam_on_passes = Some(passes);
    }
    view.counts.3 = below;
    // "(Almost) nothing" was up to max(n/200, 16) textures below plan at once, and those can be
    // the ground right in front of the camera (transit-10 jump 7: revealed with 24 below plan, the
    // plaza flat at 1 s, cobbles at 6 s). Now: at most 2, or the old tolerance once the count has
    // stayed within it for TEXTURES_TAIL_S (the last few textures get time to land; a texture that
    // never does can't hold the curtain for long).
    let tolerance = (n_tex / 200).max(16);
    if below <= tolerance && !view.camera_off {
        view.tex_within_since.get_or_insert(tt);
    } else {
        view.tex_within_since = None;
    }
    let tail_done = view.tex_within_since.is_some_and(|s| tt - s >= TEXTURES_TAIL_S);
    let textures = mats.as_ref().is_none_or(|m| m.waiting.len() < crate::loadscreen::TEXTURES_PENDING_OK)
        && texstream.as_ref().is_none_or(|_| view.cam_on_passes.is_some_and(|p| passes >= p.saturating_add(2)) && (below <= 2 || (below <= tolerance && tail_done)))
        && own_look.iter().all(|a| !a.loading)
        && vt.as_ref().is_none_or(|v| v.ready_around(view.dest));
    // (A world swap also waits for the warm-up's own backlog: probes / proxies of announced parts
    // whose pipelines Bevy doesn't know about yet, as the loading screen does.)
    let waiting = pipelines.as_ref().map_or(0, |p| p.get()) + if drawable_wait { crate::render::warmup::backlog() } else { 0 };
    // Pipelines only count once the world camera draws the destination again.
    view.pipelines_quiet = if waiting == 0 && !view.camera_off { view.pipelines_quiet.saturating_add(1) } else { 0 };
    // Drawable: the destination's tiers in and on the ground, drawn by the world camera, nothing
    // compiling. While held the transit's exposure snaps every frame (`render::postfx`), so after
    // EXPOSURE_SNAP_FRAMES such frames the reveal shows the scene at its own exposure.
    let drawable_now = world && near && view_set && ground && waiting == 0 && !view.camera_off;
    view.drawable_frames = if drawable_now { view.drawable_frames.saturating_add(1) } else { 0 };
    // Exposure converged: readbacks of the drawn destination (each one this frame's histogram mean
    // and the exposure the snap made of it) agree. Fast readbacks while the curtain waits on them.
    let snapped_frames = view.drawable_frames >= EXPOSURE_SNAP_FRAMES.max(PIPELINES_QUIET_FRAMES);
    let want_exposure = drawable_wait && settings.wait_exposure && crate::render::postfx::transit_snap_enabled();
    if want_exposure && view.phase == Phase::Held {
        bevy::post_process::auto_exposure::openhl_set_readback_period(EXPOSURE_READBACK_FRAMES);
        let seq = bevy::post_process::auto_exposure::openhl_readback_seq();
        if !snapped_frames {
            view.ae_samples.clear();
        } else if seq != view.ae_seq
            && let Some(e) = bevy::post_process::auto_exposure::openhl_exposure()
        {
            let meter = bevy::post_process::auto_exposure::openhl_meter().map(|m| m.0 + crate::render::sky::ue_ev100_offset());
            // A frame that is one flat luminance (a full-screen veil, or nothing drawn but a lit
            // clear) is not the destination, whatever the exposure made of it: never converged.
            let flat = bevy::post_process::auto_exposure::openhl_histogram().is_some_and(|(bins, _, _)| flat_histogram(&bins));
            view.ae_samples.push((if flat { f32::NAN } else { e }, meter));
            if view.ae_samples.len() > 16 {
                view.ae_samples.remove(0);
            }
        }
        view.ae_seq = seq;
    }
    let quiet = if drawable_wait {
        snapped_frames && (!want_exposure || exposure_converged(&view.ae_samples))
    } else {
        view.pipelines_quiet >= PIPELINES_QUIET_FRAMES
    };
    if quiet && drawable_wait && view.drawable_at.is_none() {
        view.drawable_at = Some(tt);
    }
    let unloaded = tiers.as_ref().is_none_or(|t| t.pending_despawns() <= UNLOADED_OK);
    let state = [arrived, world, near, ground, view_set, lod0, unloaded, textures, quiet];
    // Progress tracking: each gate's own "what's left" (lower is better). A gate whose measure
    // hasn't improved for STALL_S while it isn't met is waiting on something that won't come —
    // a mesh whose LOD0 can't reload, a texture that can't reach its mip, a pipeline that keeps
    // recompiling — so what's left is logged by name and the gate stops holding the curtain.
    // (Textures and pipelines only count while the world camera draws: before that they can't
    // move.) The 180 s cap stays as the last resort.
    let c = view.counts;
    let metric = [
        0.0,
        0.0,
        // (Near / ground / view are only measured from the destination: before `world` their
        // counts are stale zeros, which no later count could "improve" on — every jump's near and
        // view lines read "stopped improving" exactly 10 s in, transit-4.)
        if world { view.near_pending_n as f32 } else { f32::NAN },
        if !world { f32::NAN } else if ground { 0.0 } else { 1.0 + (view.near_pending_n + view.reveal_pending) as f32 },
        if world { view.reveal_pending as f32 } else { f32::NAN },
        c.4 as f32,
        tiers.as_ref().map_or(0, |t| t.pending_despawns()) as f32,
        match view.cam_on_passes {
            // Below-plan textures, plus the demand passes still needed from here.
            Some(p0) if !view.camera_off => c.3 as f32 + p0.saturating_add(2).saturating_sub(passes) as f32,
            _ => f32::NAN,
        },
        if view.camera_off { f32::NAN } else { waiting as f32 + PIPELINES_QUIET_FRAMES.saturating_sub(view.pipelines_quiet) as f32 * 0.01 },
    ];
    for g in GATES {
        if state[g as usize] {
            view.passed[g as usize] = true;
        }
    }
    let (oks, gave_up) = {
        let v = &mut *view;
        let mut long = [false; 9];
        if drawable_wait {
            for g in [Gate::Near, Gate::Ground, Gate::View, Gate::Pipelines] {
                long[g as usize] = true;
            }
        }
        step_gates(&state, &metric, tt, give_up, &long, settings.drawable_cap_s, &mut v.gate_at, &mut v.given_up, &mut v.best)
    };
    let mut all = true;
    for g in GATES {
        let i = g as usize;
        let ok = oks[i];
        if let Some(why) = gave_up[i] {
            if why == GaveUp::DrawableCap {
                let what = match g {
                    Gate::View | Gate::Near => format!("tiers not in: {}", view.pending_sample),
                    Gate::Pipelines => format!(
                        "{waiting} pipeline(s) still compiling (incl. warm-up backlog), drawn complete for {} frame(s), exposure readbacks (stops, meter EV) {:?}",
                        view.drawable_frames,
                        view.ae_samples.iter().rev().take(6).collect::<Vec<_>>()
                    ),
                    Gate::Ground => "no ground under the destination".to_owned(),
                    _ => String::new(),
                };
                warn!(
                    "transit #{}: {} not drawable {:.0} s into the world swap (drawable cap, OPENHL_TRANSIT_DRAWABLE_CAP_S); revealing anyway ({what})",
                    view.seq,
                    g.name(),
                    tt
                );
            } else if why == GaveUp::Stalled {
                let what = match g {
                    Gate::View | Gate::Near => format!("tiers not in: {}", view.pending_sample),
                    Gate::Lod0 => format!("{} mesh(es) whose LOD0 doesn't come back: {}", c.4, tiers.as_ref().map(|t| t.lod0_missing_list(view.dest, 6).join("; ")).unwrap_or_default()),
                    Gate::Textures => format!("{} texture(s) below their planned mip", c.3),
                    Gate::Pipelines => format!("{waiting} pipeline(s) still compiling"),
                    Gate::Unloaded => "despawn queue not draining".to_owned(),
                    _ => String::new(),
                };
                warn!("transit #{}: {} stopped improving for {STALL_S:.0} s; treating the rest as unattainable and going on ({what})", view.seq, g.name());
            } else {
                let c = view.counts;
                warn!(
                    "transit #{}: {} not ready {:.0} s after arriving (safety cap); revealing anyway with tiers {}/{} in, near detail pending {}, textures below plan {}, LOD0 missing {}: {}",
                    view.seq,
                    g.name(),
                    since_arrival,
                    c.1,
                    c.0,
                    c.2,
                    c.3,
                    c.4,
                    view.pending_sample
                );
            }
        }
        view.gate_ok[i] = ok;
        all &= ok;
    }
    let since_release = view.released_at.map_or(0.0, |r| tt - r);
    let wait = view.rearrived && !all && view.revealed_at.is_none();
    if wait && view.feet_wait && since_release > settings.arrival_hold_cap_s {
        warn!("transit #{}: the released spot's near set / ground still not in {:.0} s after the release (OPENHL_ARRIVAL_HOLD_CAP_S); revealing anyway", view.seq, since_release);
    }
    view.feet_wait = wait && since_release <= settings.arrival_hold_cap_s;
    view.progress = GATES.iter().zip([0.2, 0.1, 0.25, 0.1, 0.1, 0.05, 0.1, 0.05, 0.05]).filter(|(g, _)| view.gate_ok[**g as usize]).map(|(_, w)| w).sum::<f32>();
    if all && !view.acked && t.seq == view.seq {
        view.acked = true;
        view.acked_at = Some(tt);
        for mut tx in &mut links {
            tx.send::<ReliableChannel>(TransitReady(view.seq));
        }
    }
    if matches!(view.phase, Phase::Held) && now >= view.next_log && view.revealed_at.is_none() {
        view.next_log = now + 3.0;
        let pending: Vec<&str> = GATES.iter().filter(|g| !view.gate_ok[**g as usize]).map(|g| g.name()).collect();
        let ground_wait = match (&wc, ground) {
            (Some(wc), false) => format!(" | collision pending: {}", wc.ground_pending(view.dest).join(", ")),
            _ => String::new(),
        };
        let c = view.counts;
        info!(
            "transit #{}: {:.1} s, waiting for {} | tiers {}/{} in, near detail pending {}, textures below plan {}, LOD0 missing {} | pending e.g. {}{}{ground_wait}",
            view.seq,
            tt,
            pending.join(", "),
            c.1,
            c.0,
            c.2,
            c.3,
            c.4,
            view.pending_sample,
            if view.acked { ", answered the server" } else { "" }
        );
    }
    // Phase changes.
    let elapsed = now - view.since;
    let released = view.released_at.is_some();
    match view.phase {
        Phase::Departing if elapsed >= settings.floo_flame_s || arrived => {
            view.phase = Phase::Covering;
            view.since = now;
        }
        Phase::Covering if elapsed >= settings.fade_out_s => {
            view.phase = Phase::Held;
            view.since = now;
            view.covered_at = Some(tt);
        }
        // Released by the server after our answer (or its timeout) — or, with transitions off,
        // as soon as the server lets go.
        Phase::Held if released && (view.acked || !settings.enabled) && !view.feet_wait => {
            view.counts_at_reveal = view.counts;
            view.phase = Phase::Revealing;
            view.since = now;
            view.revealed_at = Some(tt);
            // What else is still settling at the reveal (transit-13 jump 7: the plaza sharpened ~5 s
            // later with no texture uploads): the terrain blend and LOD parking, read against the
            // next seconds' "terrain: blend textures rebuilt" / "lodpark:" lines.
            if view.world_swap && settings.wait_drawable {
                info!(
                    "transit #{}: world swap drawable at {} ({} drawn frame(s) with nothing compiling; destination {}; exposure readbacks (stops, meter EV) {})",
                    view.seq,
                    view.drawable_at.map_or("- (gave up)".to_owned(), |a| format!("{a:.2} s")),
                    view.drawable_frames,
                    if view.dest_separate { "a separate world" } else { "the Overland" },
                    view.ae_samples.iter().rev().take(6).rev().map(|(e, m)| format!("{e:+.2}/{}", m.map_or("-".to_owned(), |m| format!("{m:.1}")))).collect::<Vec<_>>().join(" ")
                );
            }
            info!(
                "transit #{}: revealing at {:.2} s | texstream plan {:.0} MiB (unconstrained {:.0}), {} densities pending | terrain blend ready here: {} | lodpark: {} parked, {} unparks so far | own look loading: {}",
                view.seq,
                tt,
                texstream.as_ref().map_or(0.0, |t| t.stats.plan_bytes as f32 / 1048576.0),
                texstream.as_ref().map_or(0.0, |t| t.stats.want_bytes as f32 / 1048576.0),
                view.densities_pending,
                vt.as_ref().map_or("n/a".to_owned(), |v| v.ready_around(view.dest).to_string()),
                park.as_ref().map_or(0, |p| p.parked),
                park.as_ref().map_or(0, |p| p.unparks),
                own_look.iter().any(|a| a.loading)
            );
        }
        Phase::Revealing if elapsed >= settings.fade_in_s || !settings.enabled => {
            view.phase = Phase::Idle;
            view.since = now;
            REVEALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        _ => {}
    }
}

/// Transit hardening: a curtain that has not lifted within [`TransitSettings::failsafe_s`] of its
/// jump starting, or [`FAILSAFE_AFTER_RELEASE_S`] after the server released the jump without our
/// answer, fails safe instead of hanging: it is dropped (fading in on whatever is loaded), the
/// server is told this jump is ready (it releases the hold onto its own authoritative position,
/// which the prediction then follows), and a world we render that is not the server's is swapped
/// again (`dungeons::travel::reconcile_world`). Logged loudly with what it was waiting for.
fn failsafe(
    time: Res<Time<Real>>,
    settings: Res<TransitSettings>,
    mut view: ResMut<TransitView>,
    swap: (
        Option<Res<crate::dungeons::travel::CurrentWorld>>,
        Option<Res<crate::dungeons::travel::AwaitingWorld>>,
        Option<Res<crate::dungeons::travel::SwapTask>>,
        Option<Res<crate::dungeons::travel::StagedSwap>>,
    ),
    mut players: Query<(&Transit, Option<Mut<PlayerWorld>>), With<LocalPlayer>>,
    mut links: Query<&mut MessageSender<TransitReady>, With<crate::net::NetClient>>,
) {
    if settings.failsafe_s <= 0.0 || view.failsafe || view.revealed_at.is_some() || !matches!(view.phase, Phase::Departing | Phase::Covering | Phase::Held) {
        return;
    }
    let Ok((t, world)) = players.single_mut() else { return };
    let tt = view.t();
    let unanswered_release = view.seq == t.seq && !t.active && !view.acked && view.released_at.is_some_and(|r| tt - r >= FAILSAFE_AFTER_RELEASE_S);
    if tt < settings.failsafe_s && !unanswered_release {
        return;
    }
    let (current, awaiting, task, staged) = &swap;
    let swap_busy = task.is_some() || staged.as_ref().is_some_and(|s| s.active()) || awaiting.as_ref().is_some_and(|a| a.pending());
    let pending: Vec<&str> = GATES.iter().filter(|g| !view.gate_ok[**g as usize]).map(|g| g.name()).collect();
    warn!(
        "transit #{}: FAIL-SAFE after {tt:.1} s ({}): dropping the curtain; waiting for [{}], world swap {} (seen {}, busy {swap_busy}), rendering {:?}, the server says {:?}, server {} (OPENHL_TRANSIT_FAILSAFE_S=0: keep waiting)",
        view.seq,
        if unanswered_release { "the server released this jump without our answer" } else { "the curtain cap" },
        pending.join(", "),
        view.world_swap,
        view.swap_seen,
        current.as_deref(),
        world.as_deref(),
        if t.active && t.seq == view.seq { "still holding: told it we are ready" } else { "already released" }
    );
    view.failsafe = true;
    view.feet_wait = false;
    // The server releases the hold onto its own position (an answer for the active jump only).
    if t.active && t.seq == view.seq && !view.acked {
        view.acked = true;
        view.acked_at = Some(tt);
        for mut tx in &mut links {
            tx.send::<ReliableChannel>(TransitReady(view.seq));
        }
    }
    // The world we render is not the server's and nothing is swapping: swap again.
    if let (Some(current), Some(mut w)) = (current.as_deref(), world) {
        let same = matches!(
            (current, &*w),
            (crate::dungeons::travel::CurrentWorld::Overland, PlayerWorld::Overland) | (crate::dungeons::travel::CurrentWorld::Dungeon(_), PlayerWorld::Dungeon(_))
        );
        if !same && !swap_busy {
            warn!("transit #{}: fail-safe: rendering {current:?} but the server has us in {:?}; swapping again", view.seq, *w);
            w.set_changed();
        }
    }
    view.counts_at_reveal = view.counts;
    view.phase = Phase::Revealing;
    view.since = time.elapsed_secs();
    view.revealed_at = Some(tt);
}

/// Applies the curtain's state: the stream / camera overrides, budgets, input, alpha.
fn curtain(
    mut commands: Commands,
    time: Res<Time<Real>>,
    settings: Res<TransitSettings>,
    stream_settings: Option<Res<StreamSettings>>,
    mut view: ResMut<TransitView>,
    mut over: ResMut<StreamOverride>,
    mut pivot: ResMut<PivotOverride>,
    mut tier_settings: Option<ResMut<TierSettings>>,
    mut tex: Option<ResMut<crate::texstream::TexStreamSettings>>,
    mut playable: Option<ResMut<Playable>>,
    mut tiers: Option<ResMut<Tiers>>,
    stream: Option<Res<WorldStream>>,
    foci: Query<Entity, With<TransitFocus>>,
    mut world_cams: Query<(Entity, &mut Camera, Has<bevy::ui::IsDefaultUiCamera>), (With<crate::camera::OrbitCam>, Without<CurtainCamera>)>,
    curtain_cams: Query<Entity, With<CurtainCamera>>,
) {
    let now = time.elapsed_secs();
    let elapsed = now - view.since;
    view.alpha = match view.phase {
        Phase::Idle | Phase::Departing => 0.0,
        Phase::Covering => view.alpha.max((elapsed / settings.fade_out_s.max(0.01)).clamp(0.0, 1.0)),
        Phase::Held => 1.0,
        Phase::Revealing => 1.0 - (elapsed / settings.fade_in_s.max(0.01)).clamp(0.0, 1.0),
    };
    let enabled = settings.enabled;
    // Prefetch: from the moment the curtain starts falling until it starts lifting.
    let prefetch = enabled && matches!(view.phase, Phase::Covering | Phase::Held);
    let covered = enabled && view.phase == Phase::Held;
    // A dungeon's destination is in its own world's frame: it becomes the focus once that world
    // is the one streaming (`dungeons::travel` swaps it in), not over the Overland we leave.
    // Pace (HL keeps its curtain animating; so do we): the covered budgets back off at once when
    // a frame behind the curtain runs long (each spawned entity also costs the render world's
    // prepare / queue, which the main thread's own budget doesn't see) and creep back up while
    // frames are short. Starts low: the first frame of a jump never takes the full budget.
    let dt = time.delta_secs() * 1000.0;
    // Frame-time targets: with the world camera off only the curtain is drawn, so ~10 fps is
    // fine (HL's own loading screen); with it back on (the last gates) frames stay nearer 60 ms.
    // (transit-4: one target of < 40 ms left the pace stuck at its floor — 150 spawns a frame —
    // on a machine whose frames behind the curtain were 40-60 ms with nothing loading at all,
    // and that floor, not the IO, held the curtain for 20-30 s.)
    let (halve, cut, grow) = if view.camera_off { (250.0, 140.0, 90.0) } else { (90.0, 60.0, 40.0) };
    view.pace = if !covered {
        INITIAL_PACE
    } else if dt > halve {
        (view.pace * 0.5).max(0.05)
    } else if dt > cut {
        (view.pace * 0.8).max(0.05)
    } else if dt < grow {
        (view.pace.max(0.05) * if view.camera_off { 1.2 } else { 1.1 }).min(1.0)
    } else {
        view.pace.max(0.05)
    };
    // Unload first: while the source's despawn queue is long, the destination spawns slowly (both
    // in the world at once is what makes every frame slow, and what VRAM can't hold).
    let backlog = tiers.as_ref().map_or(0, |t| t.pending_despawns());
    let spawn_pace = if backlog > 20_000 { view.pace * 0.3 } else { view.pace };
    // The request's prefetch runs until the jump starts (then the focus itself moves there).
    let pre = if matches!(view.phase, Phase::Idle | Phase::Revealing) { view.prefetch.map(|(p, _)| p) } else { None };
    // (`dark`: last frame's camera state; it changes at most once or twice a jump.)
    // Arrival pass: the focus stands in for the player's transform (the streamer, the area volumes,
    // texture / LOD focus all read it as such), i.e. the body, not the feet. Room volumes start at
    // their floor: the feet of a landing on `hwi_slytherin_int`'s floor sat in the dungeon volume
    // under it, so the curtain never loaded the room the body then stood in (the Grand Staircase
    // `/tp`: ~8 s of predicted falling after the reveal). `OPENHL_ARRIVAL_BODY_FOCUS=0`: the feet.
    let focus_at = view.dest + if settings.body_focus { Vec3::Y * (shared::movement::FLOAT_HEIGHT + 0.05) } else { Vec3::ZERO };
    let want = StreamOverride { focus: (prefetch && view.dest_streaming).then_some(focus_at), covered, prefetch: pre, pace: spawn_pace, dark: covered && view.camera_off };
    if over.focus != want.focus || over.covered != want.covered || over.prefetch != want.prefetch || over.dark != want.dark || (over.pace - want.pace).abs() > 0.02 {
        *over = want;
    }
    // The world isn't drawn behind the curtain (HL renders nothing behind its loading screen):
    // the 3D camera is off until the destination's sets are in and the source is gone, so neither
    // world's ~100-300k entities cost the render world a thing; it comes back on for the last
    // gates (pipelines compiling for what is now in view, first texture demand) before the reveal.
    // The curtain itself is drawn by its own 2D camera meanwhile.
    // (Not LOD0: its reloads follow the camera's *position*, not its rendering — waiting on it
    // here kept the camera off, so the texture / pipeline gates that need it could never start:
    // the transit-3 deadlock.)
    // Near / view count once they have really held (latched, so the camera doesn't flicker). A
    // give-up doesn't count: the reveal still waits for the real thing, and turning the camera on
    // at a give-up drew the whole world behind the curtain while it loaded (transit-9: on at
    // 14.5 s into the cave jump and 23 s into the dungeon, 66-77 ms render frames, the loading
    // pace cut to its floor; 73.9 / 78.7 s curtains). Unloaded is checked live (its first frame is
    // before the source is queued). A give-up still not met 20 s later is taken as really stuck:
    // the camera comes on so the texture / pipeline gates can finish before the safety cap.
    // A world swap into a separate world (one small tier, the source already released) turns the
    // camera on as soon as that world streams: the warm-up's probes and proxies need an active 3D
    // camera, so the destination's pipelines compile while its tier spawns instead of after it (the
    // blended layers variants take 12-17 s each on a cold driver cache). Not for the Overland: its
    // hundreds of tiers drawn behind the curtain cut the loading pace (transit-9).
    if settings.wait_drawable && view.world_swap && view.dest_separate && view.dest_streaming {
        view.prewarm_on = true;
    }
    let prewarm = view.prewarm_on;
    let render_ready = (prewarm
        || [Gate::Near, Gate::View].iter().all(|g| {
            let i = *g as usize;
            view.passed[i] || (view.given_up[i] && view.gate_at[i].is_some_and(|at| view.t() - at > GIVEN_UP_CAMERA_S))
        }))
        && view.gate_ok[Gate::Unloaded as usize];
    // (Windowed only: a headless bot has no world camera, and must never get a 2D one.)
    let off = covered && settings.camera_off && !render_ready && !world_cams.is_empty();
    if off != view.camera_off {
        view.camera_off = off;
        for (e, mut cam, default_ui) in &mut world_cams {
            cam.is_active = !off;
            if off && default_ui {
                commands.entity(e).remove::<bevy::ui::IsDefaultUiCamera>();
                view.took_default_ui = Some(e);
            }
        }
        if off {
            commands.spawn((
                Name::new("TransitCurtainCamera"),
                CurtainCamera,
                Camera2d,
                Camera { order: 20, clear_color: ClearColorConfig::Custom(Color::BLACK), ..default() },
                bevy::ui::IsDefaultUiCamera,
            ));
        } else {
            for e in &curtain_cams {
                commands.entity(e).despawn();
            }
            if let Some(e) = view.took_default_ui.take() {
                commands.entity(e).insert(bevy::ui::IsDefaultUiCamera);
            }
        }
        info!("transit #{}: world camera {} behind the curtain", view.seq, if off { "off" } else { "back on" });
    }
    if covered && let Some(ts) = tier_settings.as_mut() {
        // Despawns are cheap once nothing renders them: the source goes at full rate.
        ts.despawn_per_frame = if view.camera_off { settings.covered_despawns } else { ((settings.covered_despawns as f32 * view.pace) as usize).max(500) };
    }
    let p = covered.then_some(view.dest);
    if pivot.0 != p {
        pivot.0 = p;
    }
    // Input (camera, cursor, bots) off from the departure until the curtain starts lifting. Only
    // ever undoes its own hold, so it can't release the session's initial loading screen early.
    let hold = enabled && matches!(view.phase, Phase::Departing | Phase::Covering | Phase::Held);
    if hold != view.input_held {
        view.input_held = hold;
        if let Some(pl) = playable.as_mut() {
            pl.0 = !hold;
        }
    }
    // Budgets: up while covered, restored at the reveal; a gentle despawn rate after it.
    if let Some(ts) = tier_settings.as_mut() {
        // HL frees the streaming pool when a fast travel begins: the warm LRU (source tiers kept
        // for a quick return, and those the streamer unloads behind the curtain) goes, so it
        // never shares VRAM with the destination — except the warm tiers of regions around the
        // destination (a recently visited place, or what the request's prefetch loaded): those are
        // exactly what the player is about to need.
        if covered && let Some(t) = tiers.as_mut() {
            let keep: std::collections::HashSet<&str> = stream
                .as_ref()
                .map(|ws| {
                    ws.regions
                        .iter()
                        .filter(|r| {
                            r.always
                                || r.stream_bounds.is_none_or(|(lo, hi)| (view.dest - view.dest.clamp(lo, hi)).length() <= r.radius + 50.0)
                        })
                        .map(|r| r.key.as_str())
                        .collect()
                })
                .unwrap_or_default();
            let n = t.drop_warm_except(|k| keep.contains(k.region.as_str()));
            view.warm_dropped += n;
        }
        if covered && view.saved.is_none() {
            view.saved = Some(Saved { despawns: ts.despawn_per_frame, max_loading: ts.max_loading, tex: tex.as_deref().cloned().unwrap_or_default() });
            // More tiers parsing / loading at once (HL's async loading thread runs flat out
            // behind the curtain); the RAM spike is bounded by the destination's own set.
            ts.max_loading = ts.max_loading.max(settings.covered_max_loading);
            if let Some(tx) = tex.as_mut() {
                tx.upload_mib_per_frame *= 2.0;
                tx.uploads_per_frame *= 2;
                tx.loads_in_flight *= 2;
                tx.load_mib_in_flight *= 2.0;
            }
            commands.insert_resource(bevy::render::render_asset::RenderAssetBytesPerFrame::new((settings.covered_upload_mib * 1048576.0) as usize));
        }
        if !covered && let Some(saved) = view.saved.take() {
            // Only what the curtain raised goes back. The whole settings used to be restored, which
            // also put back the pre-jump `pool_mib` the VRAM guard (render::vram) had shrunk behind
            // the curtain: the plan grew at the reveal and its upgrades streamed in for ~5 s
            // (transit-14: 172-757 loads outstanding 2.4 s after the reveal, plan back to its
            // unconstrained 1889 MiB, the jump-7 plaza flat at 1 s, cobbled at 6 s), then the guard
            // had to shrink it again.
            if let Some(tx) = tex.as_mut() {
                tx.upload_mib_per_frame = saved.tex.upload_mib_per_frame;
                tx.uploads_per_frame = saved.tex.uploads_per_frame;
                tx.loads_in_flight = saved.tex.loads_in_flight;
                tx.load_mib_in_flight = saved.tex.load_mib_in_flight;
            }
            if let Some(mib) = stream_settings.as_ref().and_then(|s| s.upload_mib_per_frame) {
                commands.insert_resource(bevy::render::render_asset::RenderAssetBytesPerFrame::new((mib * 1048576.0) as usize));
            }
            ts.despawn_per_frame = settings.gentle_despawns.min(saved.despawns);
            ts.max_loading = saved.max_loading;
            view.gentle_until = Some(now + settings.gentle_s);
            // Remember the steady rate in the gentle window's end marker.
            view.saved = None;
            commands.insert_resource(GentleRestore(saved.despawns));
        }
        if let Some(until) = view.gentle_until
            && now >= until
        {
            view.gentle_until = None;
            commands.queue(|w: &mut World| {
                if let Some(r) = w.remove_resource::<GentleRestore>()
                    && let Some(mut ts) = w.get_resource_mut::<TierSettings>()
                {
                    ts.despawn_per_frame = r.0;
                }
            });
        }
    }
    if view.phase == Phase::Idle && !foci.is_empty() {
        for f in &foci {
            commands.entity(f).despawn();
        }
    }
}

/// The steady despawn rate to restore after the gentle window.
#[derive(Resource)]
struct GentleRestore(usize);

/// Our predicted body sits exactly at the server's pin while held (see the module doc). After a
/// release elsewhere (`TransitView::feet_wait`, arrival pass) it sits where the server's body
/// stands, at rest, until our own collision there is in: the server's body stands on a floor we
/// have not streamed yet, so a free prediction would fall through it (a rollback per update).
fn pin_predicted(
    view: Res<TransitView>,
    mut q: Query<
        (&Transit, &mut Position, &mut LinearVelocity, &mut AngularVelocity, Option<&ConfirmedHistory<Position>>, Option<&ConfirmedHistory<LinearVelocity>>),
        (With<LocalPlayer>, With<Character>),
    >,
) {
    for (t, mut pos, mut vel, mut ang, cpos, cvel) in &mut q {
        if !t.active {
            if view.feet_wait
                && let Some((_, p)) = cpos.and_then(|c| c.newest_present())
                && cvel.and_then(|c| c.newest_present()).is_none_or(|(_, v)| v.0.length() < ARRIVAL_STILL_MPS)
            {
                pos.0 = p.0;
                vel.0 = Vec3::ZERO;
                ang.0 = Vec3::ZERO;
            }
            continue;
        }
        pos.0 = t.pinned_body();
        vel.0 = Vec3::ZERO;
        ang.0 = Vec3::ZERO;
    }
}

/// Timeline + the after-reveal window → one summary line per transition.
fn measure(
    mut commands: Commands,
    time: Res<Time<Real>>,
    settings: Res<TransitSettings>,
    mut view: ResMut<TransitView>,
    tiers: Option<Res<Tiers>>,
    texstream: Option<Res<crate::texstream::TexStream>>,
) {
    if view.started.is_none() {
        return;
    }
    let dt = time.delta_secs() * 1000.0;
    let tt = view.t();
    let despawns = tiers.as_ref().map_or(0, |t| t.pending_despawns());
    let tex_mib = texstream.as_ref().map_or(0.0, |t| t.stats.committed_bytes as f32 / 1048576.0);
    match view.revealed_at {
        None => {
            if view.phase == Phase::Held {
                view.covered_frames += 1;
                view.covered_worst_ms = view.covered_worst_ms.max(dt);
                view.covered_spawned += tiers.as_ref().map_or(0, |t| t.last_frame_entities) as u64;
            }
            if let Some(t) = &tiers {
                if view.covered_frames <= 1 && view.despawn_at_start.0 == 0 {
                    view.despawn_at_start = t.despawn_totals;
                }
                view.despawn_until_reveal = t.despawn_totals;
            }
            if settings.shots.is_some() && view.phase == Phase::Held && view.shots == 0 && view.covered_at.is_some_and(|c| tt - c > 0.8) {
                shot(&mut commands, &settings, &mut view, "curtain");
            }
        }
        Some(r) => {
            if view.after.is_empty() {
                view.despawn_at_reveal = despawns;
                view.tex_mib_reveal = tex_mib;
            }
            let since = tt - r;
            if since <= AFTER_S {
                view.after.push(dt);
                view.despawn_max_after = view.despawn_max_after.max(despawns);
                if settings.shots.is_some() {
                    if view.shots <= 1 && since > settings.fade_in_s + 0.3 {
                        shot(&mut commands, &settings, &mut view, "arrived");
                    } else if view.shots == 2 && since > 6.0 {
                        shot(&mut commands, &settings, &mut view, "arrived6s");
                    }
                }
            } else {
                log_summary(&view, AFTER_S, tex_mib);
                view.started = None;
            }
        }
    }
}

/// The `transit #n summary` line (also for a jump cut short by the next one).
fn log_summary(view: &TransitView, after_s: f32, tex_mib: f32) {
    let f = |t: Option<f32>| t.map_or("-".to_owned(), |t| format!("{t:.2}"));
    let gates: Vec<String> = GATES.iter().map(|g| format!("{} {}{}", g.name(), f(view.gate_at[*g as usize]), if view.given_up[*g as usize] { "(gave up)" } else { "" })).collect();
    let a = &view.after;
    let worst = a.iter().copied().fold(0.0, f32::max);
    let over = |x: f32| a.iter().filter(|v| **v > x).count();
    let mut s = a.clone();
    s.sort_by(f32::total_cmp);
    let p99 = s.get(((s.len().max(1) - 1) as f32 * 0.99).round() as usize).copied().unwrap_or(0.0);
    info!(
        "transit #{} summary: {:?} to ({:.1}, {:.1}, {:.1}) | covered {} s, server released {} s, client ready {} s, revealed {} s | gates: {} | covered: {} frames, worst {:.0} ms | after reveal {:.0} s: {} frames, worst {:.1} ms, p99 {:.1} ms, >33 ms {}, >50 ms {}, >100 ms {} | at reveal: tiers {}/{} in, near detail pending {}, textures below plan {}, LOD0 missing {}, despawn backlog {} (max after {}), warm tiers dropped {} | curtain work: {} entities spawned, {} despawned in {:.0} ms ({} colliders in {:.0} ms) | texture pool {:.0} -> {:.0} -> {:.0} MiB",
        view.seq,
        view.kind,
        view.dest.x,
        view.dest.y,
        view.dest.z,
        f(view.covered_at),
        f(view.released_at),
        f(view.acked_at),
        f(view.revealed_at),
        gates.join(", "),
        view.covered_frames,
        view.covered_worst_ms,
        after_s,
        a.len(),
        worst,
        p99,
        over(33.4),
        over(50.0),
        over(100.0),
        view.counts_at_reveal.1,
        view.counts_at_reveal.0,
        view.counts_at_reveal.2,
        view.counts_at_reveal.3,
        view.counts_at_reveal.4,
        view.despawn_at_reveal,
        view.despawn_max_after,
        view.warm_dropped,
        view.covered_spawned,
        view.despawn_until_reveal.0.saturating_sub(view.despawn_at_start.0),
        view.despawn_until_reveal.1 - view.despawn_at_start.1,
        view.despawn_until_reveal.2.saturating_sub(view.despawn_at_start.2),
        view.despawn_until_reveal.3 - view.despawn_at_start.3,
        view.tex_mib_start,
        view.tex_mib_reveal,
        tex_mib,
    );
}

fn shot(commands: &mut Commands, settings: &TransitSettings, view: &mut TransitView, label: &str) {
    view.shots += 1;
    let Some(dir) = &settings.shots else { return };
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join(format!("transit{:02}_{:?}_{label}.png", view.count, view.kind).to_lowercase());
    info!("transit #{}: screenshot -> {}", view.seq, path.display());
    commands.spawn(Screenshot::primary_window()).observe(save_to_disk(path));
}

// ---------------------------------------------------------------------------
// The curtain (HL's loading screen layout, `crate::hlui::loading`)
// ---------------------------------------------------------------------------

#[derive(Component)]
struct CurtainRoot {
    dressed: bool,
    /// Our own progress bar (other screens drive theirs; never touch those).
    bar: Option<Entity>,
    /// The bar's and the spinner's holders (hidden for a plain fade, `TransitView::plain`).
    foot: Option<Entity>,
    corner: Option<Entity>,
    /// The plain-fade state last applied to them.
    plain_applied: Option<bool>,
}
#[derive(Component)]
struct CurtainLabel;
#[derive(Component)]
struct CurtainStage;

fn build_curtain(mut commands: Commands) {
    let root = commands
        .spawn((
            Name::new("TransitCurtain"),
            CurtainRoot { dressed: false, bar: None, foot: None, corner: None, plain_applied: None },
            Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), display: Display::None, ..default() },
            BackgroundColor(Color::BLACK.with_alpha(0.0)),
            // Under the session's own loading screen (900), over every HUD and panel.
            GlobalZIndex(899),
        ))
        .id();
    if crate::hlui::enabled() {
        commands.entity(root).insert(crate::hlui::loading::HlLoadingScreen);
    }
    commands.spawn((
        CurtainLabel,
        Text::new(""),
        TextFont { font_size: 26.0.into(), ..default() },
        TextColor(Color::srgb(0.85, 0.75, 0.5)),
        Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(170), ..default() },
        TextLayout::justify(Justify::Center),
        ChildOf(root),
    ));
    commands.spawn((
        CurtainStage,
        Text::new(""),
        TextFont { font_size: 16.0.into(), ..default() },
        TextColor(Color::srgb(0.85, 0.82, 0.74)),
        Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(130), ..default() },
        TextLayout::justify(Justify::Center),
        ChildOf(root),
    ));
}

fn draw_curtain(
    mut commands: Commands,
    view: Res<TransitView>,
    theme: Res<UiTheme>,
    mut roots: Query<(Entity, &mut CurtainRoot, &mut Node, &mut BackgroundColor)>,
    mut label: Query<(&mut Text, &mut TextFont, &mut TextColor), (With<CurtainLabel>, Without<CurtainStage>)>,
    mut stage: Query<(&mut Text, &mut TextColor), (With<CurtainStage>, Without<CurtainLabel>)>,
    mut bars: Query<&mut HlProgress>,
) {
    let Ok((root, mut cr, mut node, mut bg)) = roots.single_mut() else { return };
    let show = view.alpha > 0.0;
    let display = if show { Display::Flex } else { Display::None };
    if node.display != display {
        node.display = display;
    }
    if (bg.0.alpha() - view.alpha).abs() > 1e-3 {
        bg.0 = Color::BLACK.with_alpha(view.alpha);
    }
    if !show {
        return;
    }
    if theme.settled() && !cr.dressed {
        cr.dressed = true;
        let foot = commands
            .spawn((Node { position_type: PositionType::Absolute, left: px(0), right: px(0), bottom: px(90), flex_direction: FlexDirection::Column, align_items: AlignItems::Center, ..default() }, ChildOf(root)))
            .id();
        cr.bar = Some(ui_theme::spawn_progress(&mut commands, foot, &theme, 1.0, 0.0));
        let corner = commands.spawn((Node { position_type: PositionType::Absolute, right: px(40), bottom: px(34), ..default() }, ChildOf(root))).id();
        ui_theme::spawn_spinner(&mut commands, corner, &theme, 80.0);
        (cr.foot, cr.corner) = (Some(foot), Some(corner));
    }
    // Collision dungeon-1: a rescue's plain fade hides the bar and spinner (the label and stage
    // line are written empty below).
    let plain = view.plain();
    if cr.foot.is_some() && cr.plain_applied != Some(plain) {
        cr.plain_applied = Some(plain);
        let display = if plain { Display::None } else { Display::Flex };
        for holder in [cr.foot, cr.corner].into_iter().flatten() {
            commands.queue(move |w: &mut World| {
                if let Ok(mut ew) = w.get_entity_mut(holder)
                    && let Some(mut n) = ew.get_mut::<Node>()
                {
                    n.display = display;
                }
            });
        }
    }
    let a = view.alpha;
    if let Ok((mut text, mut font, mut color)) = label.single_mut() {
        let want = if plain { String::new() } else { format!("{}...", view.label) };
        if text.0 != want {
            text.0 = want;
        }
        // Main-thread pass: change-only writes (a rewritten `TextFont` re-measures the text and
        // re-lays out the UI every frame the curtain is up).
        let want_color = if theme.settled() {
            let f = theme.font(FontRole::Header);
            if font.font != f {
                font.font = f;
            }
            theme.gold.with_alpha(a)
        } else {
            color.0.with_alpha(a)
        };
        if color.0 != want_color {
            color.0 = want_color;
        }
    }
    if let Ok((mut text, mut color)) = stage.single_mut() {
        let line = if plain { "" } else { GATES.iter().find(|g| !view.gate_ok[**g as usize]).map_or("Ready", |g| g.stage()) };
        if text.0 != line {
            text.0 = line.to_owned();
        }
        let want_color = color.0.with_alpha(a);
        if color.0 != want_color {
            color.0 = want_color;
        }
    }
    if let Some(mut b) = cr.bar.and_then(|e| bars.get_mut(e).ok())
        && (b.target - view.progress).abs() > 1e-4
    {
        b.target = view.progress;
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    const CAP_S: f32 = 180.0;

    /// Runs `step_gates` at 10 Hz for `secs`; `frame(tt)` gives (state, metric). Returns since when
    /// every gate has stayed ok through the end of the run (None: not ok at the end), and the
    /// final give-ups.
    fn run(secs: f32, frame: impl Fn(f32) -> ([bool; 9], [f32; 9])) -> (Option<f32>, [bool; 9]) {
        run_long(secs, [false; 9], frame)
    }

    fn run_long(secs: f32, long: [bool; 9], frame: impl Fn(f32) -> ([bool; 9], [f32; 9])) -> (Option<f32>, [bool; 9]) {
        let (mut gate_at, mut given_up, mut best) = ([None; 9], [false; 9], [None; 9]);
        let mut all_since = None;
        for k in 0..=(secs * 10.0).round() as u32 {
            let tt = k as f32 * 0.1;
            let (state, metric) = frame(tt);
            let (oks, _) = step_gates(&state, &metric, tt, tt > CAP_S, &long, DRAWABLE_CAP_S, &mut gate_at, &mut given_up, &mut best);
            if oks.iter().all(|o| *o) {
                all_since.get_or_insert(tt);
            } else {
                all_since = None;
            }
        }
        (all_since, given_up)
    }

    /// render-136 watch #1: LOD0 stops improving and gives up at ~10 s while textures are still
    /// streaming in (done at 25 s). The give-up must keep counting, so everything is ready once the
    /// textures land — not at the 180 s safety cap.
    #[test]
    fn given_up_gate_keeps_counting_while_another_finishes() {
        let lod0 = Gate::Lod0 as usize;
        let tex = Gate::Textures as usize;
        let (at, given_up) = run(60.0, |tt| {
            let mut state = [true; 9];
            let mut metric = [0.0; 9];
            state[lod0] = false;
            metric[lod0] = 3.0;
            // Textures improving steadily until they land.
            state[tex] = tt >= 25.0;
            metric[tex] = (25.0 - tt).max(0.0) * 10.0;
            (state, metric)
        });
        let at = at.expect("never released within 60 s (would wait for the 180 s cap)");
        assert!((25.0..25.5).contains(&at), "released at {at:.1} s, expected when textures land at 25 s");
        assert!(given_up[lod0] && !given_up[tex]);
    }

    /// The same pattern for a gate that held and then went back (textures dropping below plan
    /// again): it is stall-tracked from there and gives up, instead of waiting for the cap.
    #[test]
    fn regressed_gate_gives_up_instead_of_waiting_for_the_cap() {
        let tex = Gate::Textures as usize;
        let (at, given_up) = run(60.0, |tt| {
            let mut state = [true; 9];
            let mut metric = [0.0; 9];
            state[tex] = tt < 5.0;
            metric[tex] = if tt < 5.0 { 0.0 } else { 4.0 };
            (state, metric)
        });
        let at = at.expect("never released within 60 s (would wait for the 180 s cap)");
        assert!((15.0..15.5).contains(&at), "released at {at:.1} s, expected ~10 s after the regression at 5 s");
        assert!(given_up[tex], "the regressed textures gate gave up");
    }

    /// A gate still improving never stalls; only the safety cap lets it go.
    #[test]
    fn improving_gate_waits_for_the_cap() {
        let tex = Gate::Textures as usize;
        let (at, given_up) = run(CAP_S + 5.0, |tt| {
            let mut state = [true; 9];
            let mut metric = [0.0; 9];
            state[tex] = false;
            metric[tex] = 10_000.0 - tt;
            (state, metric)
        });
        let at = at.expect("released at the cap");
        assert!(at > CAP_S && at < CAP_S + 0.5, "released at {at:.1} s");
        assert!(given_up[tex]);
    }

    /// White-dungeon root cause: a world swap's one dungeon tier (view set "tiers not in: dungeon")
    /// and its pipelines show no progress for 10+ s while they load / compile. As drawable gates they
    /// hold the curtain until they really hold (here 35 s), not 10 s in; the other gates still stall.
    #[test]
    fn drawable_gates_wait_past_the_stall_window() {
        let (view, pipes, lod0) = (Gate::View as usize, Gate::Pipelines as usize, Gate::Lod0 as usize);
        let mut long = [false; 9];
        long[Gate::Near as usize] = true;
        long[view] = true;
        long[Gate::Ground as usize] = true;
        long[pipes] = true;
        let (at, given_up) = run_long(60.0, long, |tt| {
            let mut state = [true; 9];
            let mut metric = [0.0; 9];
            state[view] = tt >= 20.0;
            metric[view] = 1.0;
            state[pipes] = tt >= 35.0;
            metric[pipes] = 459.0;
            state[lod0] = false;
            metric[lod0] = 2.0;
            (state, metric)
        });
        let at = at.expect("released once the destination is drawable");
        assert!((35.0..35.5).contains(&at), "released at {at:.1} s, expected when the pipelines finish at 35 s");
        assert!(!given_up[view] && !given_up[pipes] && given_up[lod0]);
    }

    /// The exposure gate: three readbacks within 0.5 EV in both exposure and meter; a meter that
    /// alternates (the RC41 two-value meter) or an exposure still moving is not converged.
    #[test]
    fn exposure_convergence() {
        assert!(!exposure_converged(&[(11.4, Some(-0.9)), (11.4, Some(-0.9))]), "too few readbacks");
        assert!(exposure_converged(&[(0.9, Some(10.7)), (11.4, Some(-0.9)), (11.5, Some(-1.0)), (11.43, Some(-0.85))]));
        assert!(!exposure_converged(&[(11.4, Some(-1.0)), (0.5, Some(13.5)), (11.4, Some(-1.0))]), "alternating meter");
        assert!(!exposure_converged(&[(8.0, Some(-1.0)), (9.0, Some(-1.0)), (10.0, Some(-1.0))]), "exposure still moving");
        assert!(exposure_converged(&[(11.4, None), (11.4, None), (11.45, None)]), "black frames agree");
        assert!(!exposure_converged(&[(11.4, None), (11.4, Some(-1.0)), (11.4, Some(-1.0))]), "black then metered");
        assert!(!exposure_converged(&[(f32::NAN, Some(1.0)), (11.4, Some(1.0)), (11.4, Some(1.0))]), "a flat frame among them");
        let mut veil = vec![0u32; 64];
        veil[63] = 1000;
        assert!(flat_histogram(&veil));
        let mut cave = vec![0u32; 64];
        cave[0] = 400;
        for (i, b) in cave.iter_mut().enumerate().skip(46) {
            *b = 30 + i as u32;
        }
        assert!(!flat_histogram(&cave));
        let mut black = vec![0u32; 64];
        black[0] = 1000;
        assert!(!flat_histogram(&black), "all below the range is not a lit flat frame");
    }

    /// ...and never past their own cap: a drawable gate that never holds gives up at `DRAWABLE_CAP_S`.
    #[test]
    fn drawable_gates_give_up_at_their_cap() {
        let pipes = Gate::Pipelines as usize;
        let mut long = [false; 9];
        long[pipes] = true;
        let (at, given_up) = run_long(DRAWABLE_CAP_S + 5.0, long, |_| {
            let mut state = [true; 9];
            state[pipes] = false;
            let mut metric = [0.0; 9];
            metric[pipes] = 3.0;
            (state, metric)
        });
        let at = at.expect("released at the drawable cap");
        assert!(at > DRAWABLE_CAP_S && at < DRAWABLE_CAP_S + 0.5, "released at {at:.1} s");
        assert!(given_up[pipes]);
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    fn world() -> (World, Schedule) {
        // The dungeon forget runs on the async pool.
        bevy::tasks::AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);
        let mut w = World::new();
        w.insert_resource(Time::<Real>::default());
        w.init_resource::<TransitView>();
        w.init_resource::<Messages<crate::floo::travel::FlooTravelRequest>>();
        w.init_resource::<Messages<crate::dungeons::markers::DungeonEnterInput>>();
        w.init_resource::<Messages<TravelRefused>>();
        let mut s = Schedule::default();
        s.add_systems((prefetch_requests, purge_cancelled_prefetch.after(prefetch_requests)));
        (w, s)
    }

    /// render-104: a refused request drops its destination prefetch and starts the warm-tier purge
    /// there; a failed (sputtered) jump purges around its destination; the dungeon world being
    /// prefetched is forgotten. Both systems initialise and run in a World.
    #[test]
    fn refused_travel_releases_the_prefetch() {
        let (mut w, mut s) = world();
        let dest = Vec3::new(100.0, 5.0, -40.0);
        {
            let mut v = w.resource_mut::<TransitView>();
            v.prefetch = Some((dest, 0.0));
            v.dungeon_prefetch = Some("Azkaban_Dungeon".into());
        }
        w.write_message(TravelRefused(shared::net::TravelRefusal::Refused));
        s.run(&mut w);
        let v = w.resource::<TransitView>();
        assert_eq!(v.prefetch, None);
        assert_eq!(v.dungeon_prefetch, None);
        assert_eq!(v.purge.map(|(p, _)| p), Some(dest));

        let (mut w, mut s) = world();
        w.resource_mut::<TransitView>().dest = dest;
        w.write_message(TravelRefused(shared::net::TravelRefusal::Aborted));
        s.run(&mut w);
        assert_eq!(w.resource::<TransitView>().purge.map(|(p, _)| p), Some(dest));

        // Nothing pending: a refusal changes nothing.
        let (mut w, mut s) = world();
        w.write_message(TravelRefused(shared::net::TravelRefusal::Refused));
        s.run(&mut w);
        assert_eq!(w.resource::<TransitView>().purge, None);

        // "Already travelling": held for the grace period (a duplicate of an accepted request
        // is answered before its jump shows), then a cancel if no jump of ours started.
        let (mut w, mut s) = world();
        w.resource_mut::<TransitView>().prefetch = Some((dest, 0.0));
        w.write_message(TravelRefused(shared::net::TravelRefusal::Busy));
        s.run(&mut w);
        assert!(w.resource::<TransitView>().prefetch.is_some(), "held during the grace");
        w.resource_mut::<Time<Real>>().advance_by(std::time::Duration::from_secs_f32(BUSY_GRACE_S + 0.1));
        s.run(&mut w);
        let v = w.resource::<TransitView>();
        assert_eq!(v.prefetch, None);
        assert_eq!(v.purge.map(|(p, _)| p), Some(dest));

        // Refused as "already travelling" during another jump (a `/tp`): that jump isn't the
        // request's own, so the grace ends in a cancel.
        let (mut w, mut s) = world();
        let me = w.spawn((LocalPlayer, shared::combat::CombatState::default(), Position(Vec3::ZERO), Transit { seq: 3, active: true, ..Default::default() })).id();
        s.run(&mut w);
        w.resource_mut::<TransitView>().prefetch = Some((dest, 0.0));
        w.resource_mut::<TransitView>().request_seq = Some(3);
        w.write_message(TravelRefused(shared::net::TravelRefusal::Busy));
        s.run(&mut w);
        assert!(w.resource::<TransitView>().prefetch.is_some(), "the running /tp is not ours");
        w.resource_mut::<Time<Real>>().advance_by(std::time::Duration::from_secs_f32(BUSY_GRACE_S + 0.1));
        s.run(&mut w);
        assert_eq!(w.resource::<TransitView>().purge.map(|(p, _)| p), Some(dest));
        // ...whereas a new jump (another seq) is the request's own: kept, no purge.
        let (mut w2, mut s2) = world();
        w2.spawn((LocalPlayer, shared::combat::CombatState::default(), Position(Vec3::ZERO), Transit { seq: 4, active: true, ..Default::default() }));
        w2.resource_mut::<TransitView>().prefetch = Some((dest, 0.0));
        w2.resource_mut::<TransitView>().request_seq = Some(3);
        w2.write_message(TravelRefused(shared::net::TravelRefusal::Busy));
        s2.run(&mut w2);
        assert_eq!(w2.resource::<TransitView>().prefetch, None);
        assert_eq!(w2.resource::<TransitView>().purge, None);
        let _ = me;
    }

    /// Only regions within `PURGE_M` of the point are purged.
    #[test]
    fn purge_picks_regions_near_the_point() {
        let b = |c: Vec3| Some((c - Vec3::splat(10.0), c + Vec3::splat(10.0)));
        let regions = [("near", b(Vec3::new(50.0, 0.0, 0.0))), ("far", b(Vec3::new(500.0, 0.0, 0.0))), ("unbounded", None)];
        let got = regions_near(regions.iter().map(|(k, b)| (*k, *b)), Vec3::ZERO);
        assert!(got.contains("near") && !got.contains("far") && !got.contains("unbounded"));
    }

    /// The notice texts the server sends are recognised: refusals, "already travelling" (deferred),
    /// a failed Floo jump; an unrelated notice is not.
    #[test]
    fn refusal_notices_are_recognised() {
        use shared::net::*;
        assert_eq!(travel_refusal(&format!("{REFUSED_GO}this way is sealed")), Some(TravelRefusal::Refused));
        assert_eq!(travel_refusal(&format!("{REFUSED_FLOO}Stand at a Floo Flame to travel")), Some(TravelRefusal::Refused));
        assert_eq!(travel_refusal(&format!("{FLOO_SPUTTERED} — you step back out, powder refunded.")), Some(TravelRefusal::Aborted));
        assert_eq!(travel_refusal(&format!("{REFUSED_GO}{ALREADY_TRAVELLING}")), Some(TravelRefusal::Busy));
        assert_eq!(travel_refusal("This area is dangerous for your Year"), None);
    }
}


#[cfg(test)]
mod arrival_tests {
    use super::*;

    /// Arrival pass: `gates` and `pin_predicted` initialise in a World with physics. A release
    /// 24 m under the gated destination (the Grand Staircase `/tp`) moves the destination to the
    /// released feet and keeps the curtain down; meanwhile the predicted body is held where the
    /// server's stands (not falling); off (`arrival_hold: false`) nothing changes.
    #[test]
    fn arrival_hold_regates_and_holds_the_body() {
        use bevy::ecs::system::RunSystemOnce;
        let run = |hold: bool| {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()));
            app.init_asset::<Mesh>();
            app.finish();
            app.cleanup();
            app.update();
            app.insert_resource(TransitSettings { arrival_hold: hold, ..default() });
            let landing_body = Vec3::new(70.0, -18.0 + shared::movement::FLOAT_HEIGHT + 0.05, -100.0);
            let mut cpos = ConfirmedHistory::<Position>::default();
            cpos.insert_present(lightyear::prelude::Tick(10), Position(landing_body));
            let mut cvel = ConfirmedHistory::<LinearVelocity>::default();
            cvel.insert_present(lightyear::prelude::Tick(10), LinearVelocity(Vec3::ZERO));
            let t = Transit { seq: 3, active: false, kind: TransitKind::Teleport, pin: Vec3::new(70.0, 6.0, -100.0), dest: Vec3::new(70.0, 6.0, -100.0), arrived: true };
            let me = app
                .world_mut()
                .spawn((LocalPlayer, Character, t, Position(t.pinned_body()), LinearVelocity(Vec3::NEG_Y * 5.0), AngularVelocity::ZERO, cpos, cvel))
                .id();
            let view = TransitView {
                phase: Phase::Held,
                seq: 3,
                kind: TransitKind::Teleport,
                dest: t.dest,
                acked: true,
                started: Some(Instant::now()),
                released_at: Some(0.0),
                ..default()
            };
            app.insert_resource(view);
            let w = app.world_mut();
            w.run_system_once(gates).expect("gates params valid");
            w.run_system_once(pin_predicted).expect("pin_predicted params valid");
            let v = w.resource::<TransitView>();
            (v.rearrived, v.feet_wait, v.dest, v.phase, w.get::<Position>(me).unwrap().0, w.get::<LinearVelocity>(me).unwrap().0)
        };
        let (rearrived, wait, dest, phase, pos, vel) = run(true);
        assert!(rearrived && wait, "re-gated at the released spot and waiting");
        assert!((dest - Vec3::new(70.0, -18.0, -100.0)).length() < 0.01, "the destination is the released feet: {dest}");
        assert_eq!(phase, Phase::Held, "the curtain stays down");
        assert!((pos.y - (-18.0 + shared::movement::FLOAT_HEIGHT + 0.05)).abs() < 1e-4 && vel == Vec3::ZERO, "held where the server's body stands: {pos} {vel}");
        let (rearrived, wait, dest, _, pos, _) = run(false);
        assert!(!rearrived && !wait && dest.y == 6.0, "OPENHL_ARRIVAL_HOLD=0: as before");
        assert!(pos.y > 6.0, "and the body is not moved");
    }
}

#[cfg(test)]
mod hardening_tests {
    use std::time::Duration;

    use bevy::ecs::system::RunSystemOnce;

    use super::*;
    use crate::dungeons::travel::{AwaitingWorld, CurrentWorld, StagedSwap};

    /// A windowed-like World (the dungeon streamer's resources present, so world swaps are judged)
    /// with physics for `gates`' ground ray, and our player on `t` in `world`.
    fn app(settings: TransitSettings, rendering: CurrentWorld, t: Transit, world: PlayerWorld) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.update();
        app.insert_resource(settings).insert_resource(rendering).init_resource::<AwaitingWorld>().init_resource::<StagedSwap>();
        let me = app.world_mut().spawn((LocalPlayer, Character, t, world, Position(t.pinned_body()), LinearVelocity::ZERO, AngularVelocity::ZERO)).id();
        (app, me)
    }

    fn ago(s: u64) -> Option<Instant> {
        Instant::now().checked_sub(Duration::from_secs(s))
    }

    fn frame(app: &mut App) {
        let w = app.world_mut();
        w.run_system_once(watch).expect("watch params valid");
        w.run_system_once(gates).expect("gates params valid");
        w.run_system_once(failsafe).expect("failsafe params valid");
    }

    /// RC60 gate, item 11: a curfew escort behind a curtain that still carried a world swap from a
    /// Dungeon jump inside the world we render (no swap ever ran). Before: the World gate never held,
    /// so the curtain never lifted, even after the server released the jump ("waiting for world"
    /// for 1,478 s). Now: after the grace it goes on as an in-world teleport and reveals on release.
    /// `same_world_degrade: false` (= `OPENHL_TRANSIT_SAME_WORLD_DEGRADE=0`, fail-safe off too)
    /// reproduces the hang. `watch`, `gates` and `failsafe` initialise and run in a World.
    #[test]
    fn world_swap_into_the_current_world_degrades_instead_of_hanging() {
        let run = |degrade: bool| {
            let dest = Vec3::new(18.4, 22.0, -71.6);
            let t = Transit { seq: 7, active: true, kind: TransitKind::Curfew, pin: dest, dest, arrived: true };
            let settings = TransitSettings { same_world_degrade: degrade, failsafe_s: 0.0, ..default() };
            let (mut app, me) = app(settings, CurrentWorld::Overland, t, PlayerWorld::Overland);
            app.insert_resource(TransitView {
                phase: Phase::Held,
                seq: 7,
                kind: TransitKind::Curfew,
                dest,
                started: ago(5),
                world_swap: true,
                swap_seen: false,
                same_world_since: Some(0.0),
                ..default()
            });
            for _ in 0..(FOCUSED_FRAMES + PIPELINES_QUIET_FRAMES + 4) {
                frame(&mut app);
            }
            // The server releases the escort.
            app.world_mut().get_mut::<Transit>(me).unwrap().active = false;
            for _ in 0..3 {
                frame(&mut app);
            }
            let v = app.world().resource::<TransitView>();
            (v.phase, v.world_swap, v.gate_ok[Gate::World as usize], v.acked)
        };
        let (phase, swap, world, acked) = run(true);
        assert!(!swap && world && acked, "degraded to an in-world teleport and answered: swap {swap}, world {world}, acked {acked}");
        assert!(matches!(phase, Phase::Revealing | Phase::Idle), "the curtain lifts: {phase:?}");
        let (phase, swap, world, acked) = run(false);
        assert!(swap && !world && !acked && phase == Phase::Held, "the RC60 hang: {phase:?}, swap {swap}, world {world}, acked {acked}");
    }

    /// A curtain stuck on something no gate gives up on (here: rendering a dungeon while the server
    /// has us in the Overland and nothing swapping) is dropped by the fail-safe at its cap, and the
    /// still-holding server is answered; `failsafe_s: 0` (= `OPENHL_TRANSIT_FAILSAFE_S=0`) waits on.
    #[test]
    fn stuck_curtain_fails_safe_at_the_cap() {
        let run = |cap: f32| {
            let dest = Vec3::new(6.1, 23.0, -80.0);
            let t = Transit { seq: 8, active: true, kind: TransitKind::Dungeon, pin: dest, dest, arrived: true };
            let settings = TransitSettings { same_world_degrade: true, failsafe_s: cap, ..default() };
            let (mut app, _) = app(settings, CurrentWorld::Dungeon("Sanctuary".into()), t, PlayerWorld::Overland);
            app.insert_resource(TransitView { phase: Phase::Held, seq: 8, kind: TransitKind::Dungeon, dest, started: ago(FAILSAFE_S as u64 + 1), world_swap: true, ..default() });
            for _ in 0..3 {
                frame(&mut app);
            }
            let v = app.world().resource::<TransitView>();
            (v.phase, v.failsafe, v.acked)
        };
        let (phase, failed_safe, acked) = run(FAILSAFE_S);
        assert!(failed_safe && acked && matches!(phase, Phase::Revealing | Phase::Idle), "dropped and answered: {phase:?}");
        let (phase, failed_safe, acked) = run(0.0);
        assert!(!failed_safe && !acked && phase == Phase::Held, "OPENHL_TRANSIT_FAILSAFE_S=0: still waiting");
    }

    /// The server released the jump without our answer (its own timeout): the curtain gives it
    /// FAILSAFE_AFTER_RELEASE_S more, then fails safe, long before the cap.
    #[test]
    fn unanswered_release_fails_safe_early() {
        let run = |released_ago: u64| {
            let dest = Vec3::new(6.1, 23.0, -80.0);
            let t = Transit { seq: 8, active: false, kind: TransitKind::Teleport, pin: dest, dest, arrived: true };
            let (mut app, _) = app(TransitSettings::default(), CurrentWorld::Dungeon("Sanctuary".into()), t, PlayerWorld::Overland);
            let started = 60;
            app.insert_resource(TransitView {
                phase: Phase::Held,
                seq: 8,
                kind: TransitKind::Teleport,
                dest,
                started: ago(started),
                released_at: Some((started - released_ago) as f32),
                world_swap: true,
                ..default()
            });
            frame(&mut app);
            let v = app.world().resource::<TransitView>();
            (v.phase, v.failsafe)
        };
        let (phase, failed_safe) = run(FAILSAFE_AFTER_RELEASE_S as u64 + 2);
        assert!(failed_safe && phase != Phase::Held, "{phase:?}");
        let (phase, failed_safe) = run(5);
        assert!(!failed_safe && phase == Phase::Held, "still within the grace after the release");
    }
}
