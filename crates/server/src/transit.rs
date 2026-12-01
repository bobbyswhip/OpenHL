//! One travel state machine for every long jump (docs/design/transitions.md): the console's
//! `/tp`, Floo, dungeon doors, the KO respawn and the curfew escort.
//!
//! The holds that start a jump stay where they were (`floo::FlooHold`, `dungeons::DungeonHold`:
//! the departure phase, body pinned at the fireplace / door while the flame plays), and every
//! one of them ends in a plain [`TpHold`]: the body pinned at the destination until it may drop.
//! This module owns that last phase and what every phase shares:
//!
//! - **[`Transit`]** (replicated, never removed): mirrors whichever hold is on the player —
//!   `seq` bumps per jump, `pin` is where the body is held, `dest` where it is going. The owner
//!   covers its screen, prefetches `dest`, pins its predicted body to the same spot and answers
//!   [`TransitReady`] once its own copy of the destination is in.
//! - **Departure focus**: while the body is still pinned at the departure point, a
//!   [`CollisionFocus`] at the destination streams its collision (without it the destination
//!   only started loading once the hold timed out: every Floo trip waited the full 20 s).
//! - **Exact pins**: after every physics step held bodies are put back at their pin with zero
//!   velocity — the client does the same, so the predicted and the server's state are equal
//!   while held (no rollbacks), whatever collision either side has loaded under them.
//! - **Release** ([`release_held`]): ground loaded and hit (as before), **and** the owner's
//!   [`TransitReady`] for this `seq` (HL keeps the player behind the loading curtain until its
//!   streaming completes), each with a hard timeout, so a hold can never outlive its jump.
//!
//! API for other systems: [`begin`] (respawn, curfew, any server-side teleport); a player is
//! travelling while it has a [`TpHold`] / `FlooHold` / `DungeonHold` (Floo / dungeon requests are
//! refused then, and every hold now ends on a timeout). `OPENHL_TRANSIT=0` = the old behaviour (no
//! departure focus, no client wait, no exact pins) for A/B.

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::prelude::*;
use lightyear::prelude::{MessageReceiver, server::ClientOf};
use shared::{
    movement::FLOAT_HEIGHT,
    net::{Transit, TransitKind, TransitReady},
    worldcol::{CLEAR_SEARCH_RADIUS_M, CollisionFocus, LANDING_STEP_M, Placement, WorldCollision, column_floors_in, landing_floor},
};

use shared::net::PlayerName;

use crate::{ClientInfo, ServerPlayer};

/// No collision under the target after this long: release anyway (was the only bound, and only
/// once the ground counted as loaded — a never-ready region held the player forever).
const GROUND_TIMEOUT_S: f32 = 20.0;
/// The ground under the target is still being built or loaded (a cold cache: the region's tiers are
/// exported from the install on first use; render-124's fresh server home was still building
/// Hogsmeade's terrain tile 26 s after a `/tp` and returned the player with "no ground found"):
/// keep holding while that work is in progress, up to this long. Below the client's 180 s curtain cap.
const BUILDING_GROUND_TIMEOUT_S: f32 = 170.0;
/// Ground hit far below the asked-for height: wait this long for the real floor first (the
/// regions under the point are already all in by then: `ground_ready` holds before the ray).
const FAR_BELOW_WAIT_S: f32 = 4.0;
/// The owner never answered: release anyway (its curtain holds until ready, capped at 180 s).
const ACK_TIMEOUT_S: f32 = 200.0;
/// A hold waiting only for its client this long (and every this long after) is logged as possibly
/// stuck (transit hardening; log only).
const ACK_STUCK_LOG_S: f32 = 30.0;
/// No floor within 2 m above / 10 m below the target: look for the surface over it from this
/// far up (a target placed under the ground).
const HIGH_PROBE_M: f32 = 40.0;
/// Still nothing: the nearest surface further below (a target far above the ground) or above
/// (deep under it) within these.
const DEEP_PROBE_M: f32 = 1500.0;
const UP_PROBE_M: f32 = 500.0;
/// render-128: the landing column scan ([`landing_floors`]) reaches this far under the asked-for
/// feet (a target 2.45 m over the Great Hall's floor must still see the floor under the blocker
/// over its tables).
const LANDING_BELOW_M: f32 = 4.0;

/// Fall guard (stab-1): a walking body falling this fast for this long with no surface at all
/// under it is in a hole in the world (polish-9 plaza: fell from y 8 to -683, frames collapsed,
/// watchdog exit 5): it goes back to its last safe footing.
const VOID_FALL_S: f32 = 0.6;
const VOID_FALL_VY: f32 = -6.0;
/// Rays this long find any real floor under a falling body.
const VOID_RAY_M: f32 = 2000.0;
/// Grounded this long (and not bouncing) makes a spot safe.
const SAFE_AFTER_S: f32 = 0.5;
/// rc89: airborne on foot this long (s) with the fall going on: saves write the last safe footing,
/// not the body's position (`persist::Persisted::save_feet`).
const SAVE_AIRBORNE_S: f32 = 1.0;
/// rc89: how often (s) a walking body's capsule is checked for being inside world geometry.
const SOLID_CHECK_S: f32 = 0.25;

/// Stranded guard (RC22): a body on foot or swimming that has fallen this far (m) below its last
/// safe footing, is not standing on anything, keeps pushing and gets nowhere for
/// [`STRAND_RESCUE_S`] is in a hole the world has no way out of (the owner walked off the Viaduct
/// Courtyard's lower terrace — its spline rail exports 17 cm tall — fell 65 m into the harbour
/// water and swam into a dead end: "fell through and got stuck. Now I can't move"). It goes back
/// to that footing. A real swim or slide makes progress and is never touched.
///
/// RC23 (render-132 part 12): a body **in water** (swimming, or walking the bed under a swim
/// volume's surface) that pushes and gets nowhere is stranded whatever its height relative to the
/// last footing — and water is never footing: a `/tp` into the harbour released the body on the
/// seabed (y −77.8), that seabed became the "last safe footing", and the drop rule could never
/// fire for the dead end 8 m above it.
///
/// RC24 (render-133 part 12 / B): the gate's bot swam into the quay dead end and let go of the
/// stick ~7 s later (its `run jog 180 25` ran out); the rule above needed 8 s of pushing plus up
/// to two 3 s progress windows, so nothing fired. The water rule now judges progress over a
/// trailing window every frame and rescues within ~9 s ([`WET_WINDOW_S`], [`WET_RESCUE_S`]).
const STRAND_DROP_M: f32 = 12.0;
const STRAND_RESCUE_S: f32 = 8.0;
/// Stuck guard (RC22): walking, pushing, the shared unstick (`movement::character_sweep`, 45-tick
/// cycles) keeps firing and the body still gets nowhere for this long: back to the last footing
/// (the ordinary hold then lands it on a clear spot, `release_held`).
const STUCK_RESCUE_S: f32 = 4.0;
/// Progress is judged from a trail of the body's feet, sampled every [`TRAIL_SAMPLE_S`] over the
/// last [`TRAIL_S`] (RC24, render-133 part 12 / B: the old single probe compared the feet with
/// where they were at the start of a fixed 3 s window, so a body that swam most of a window and
/// then hit a wall was "progressing" until the *next* window completed — a dead end was noticed
/// anywhere from 0 to 6 s late, and the harbour bot had let go of the stick by then). The trailing
/// sample at least `window` s old is compared with the feet now, every frame.
const TRAIL_SAMPLE_S: f32 = 0.5;
const TRAIL_S: f32 = 6.0;
const TRAIL_N: usize = (TRAIL_S / TRAIL_SAMPLE_S) as usize + 1;
/// Stuck / pit guards: under [`PROGRESS_M`] of horizontal movement over the trailing
/// [`PROGRESS_WINDOW_S`] is no progress.
const PROGRESS_WINDOW_S: f32 = 3.0;
const PROGRESS_M: f32 = 1.5;
/// Stranded in water (RC24): pushing, and the feet have moved under [`WET_PROGRESS_M`] horizontally
/// over the trailing [`WET_WINDOW_S`] (a treading swimmer's buoyancy jitter is ~0.1 m/s and gets
/// nowhere; a free swimmer at the slowest held stick covers 3 m) for [`WET_RESCUE_S`]: rescued.
/// From the moment a 2.5 m/s swimmer hits a dead end that is 6 − 1/2.5 + 3 ≈ 8.6 s (+ one sample).
const WET_WINDOW_S: f32 = 6.0;
const WET_PROGRESS_M: f32 = 1.0;
const WET_RESCUE_S: f32 = 3.0;
/// A held move stick: `world_move` length² above this (|stick| > 0.2, i.e. ≥ 0.5 m/s of swim). Was
/// 0.25 (|stick| > 0.5): a gamepad half-stick into a quay wall never counted as pushing.
const INPUT_HELD_SQ: f32 = 0.04;
/// rc93: a hold whose pin is on a flying stair waits at most this long (s) for the flight to be
/// standing ground (`ambient::Staircases::pending_at`; a build is solid within a frame or two).
pub(crate) const STAIR_HOLD_WAIT_S: f32 = 5.0;
/// rc93 held guard ([`tuning::HELD_RESCUE_S`]): the feet within this (m, 3D) of where they were
/// that long ago is "not moving".
const HELD_M: f32 = 0.5;
/// A rescue goes to the last footing at least this far (m) from where the body is stuck; the one
/// before it when the latest is right there (the body stood still, then wedged itself 20 cm on).
const RESCUE_MIN_M: f32 = 1.0;
/// Collision dungeon-1: a candidate footing is checked against the collision at most this often
/// (s) per player ([`footing_ok`]: 6 rays + 1 capsule overlap).
const SAFE_VERIFY_S: f32 = 0.2;
/// [`footing_ok`]: the centre ray finds a walkable floor within this far below the feet (m).
const FOOTING_DROP_M: f32 = 0.5;
/// `OPENHL_FOOTING_CHECK=0`: A/B only, record and use footings unchecked (the pre-dungeon-1
/// behaviour: any grounded spot, the capsule's rim on a ledge's lip included).
fn footing_check_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FOOTING_CHECK").map_or(true, |v| v != "0"))
}

/// Collision dungeon-1 (2026-10-15): whether `feet` is a footing a rescue may put a body on, on the
/// collision loaded now: a walkable floor right under the centre (not just under the capsule's
/// rim), ground under the whole footprint ([`shared::worldcol::supported`]) and room for the
/// standing capsule ([`shared::worldcol::capsule_blocked`]). The Cairn vault hallway's "last safe
/// footing" was the body's last grounded frame at the hallway's end, its centre already 0.5 m past
/// the floor's edge over the void (grounded only by the capsule's rim): the rescue put it back
/// there, the release found no floor under it and landed it 28 m up, inside the mountain.
pub(crate) fn footing_ok(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> bool {
    let up = 0.3;
    let centre = spatial
        .cast_ray_predicate(feet + Vec3::Y * up, Dir3::NEG_Y, up + FOOTING_DROP_M, true, filter, &|e| !ignore(e))
        .is_some_and(|h| h.distance > 1e-4 && h.normal.y.abs() >= shared::movement::WALKABLE_NORMAL_Y);
    centre && shared::worldcol::supported(spatial, filter, ignore, feet) && !shared::worldcol::standing_blocked(spatial, filter, ignore, feet)
}

/// A player's last safe footing and its current fall ([`fall_guard`]).
#[derive(Component, Default, Debug, Clone, Copy)]
pub struct FallGuard {
    /// Feet where the body last stood still on the ground.
    pub safe: Option<Vec3>,
    /// The footing before `safe` (at least 2 m away from it; [`Self::record_footing`]).
    prev_safe: Option<Vec3>,
    /// The footing a walk on from `prev_safe` is measured from ([`Self::record_footing`]).
    walked_from: Option<Vec3>,
    /// rc174: held for a journey since the last footing: the next one starts a new history.
    journeyed: bool,
    /// Which world `safe` belongs to ([`world_tag`]): a footing never carries across worlds.
    world: u64,
    grounded_s: f32,
    airborne_s: f32,
    next_probe: f32,
    /// Next time a candidate footing may be checked against the collision ([`SAFE_VERIFY_S`]).
    next_verify: f32,
    rescues: u32,
    /// Stranded (dry pit) / stranded in water / stuck guards: seconds accumulated.
    strand_s: f32,
    wet_s: f32,
    stuck_s: f32,
    /// Where the feet were, sampled every [`TRAIL_SAMPLE_S`] (oldest first; `trail_len` in use).
    trail: [(f32, Vec3); TRAIL_N],
    trail_len: u8,
    /// rc89: seconds the standing capsule has been inside world geometry, and the next check.
    solid_s: f32,
    next_solid: f32,
    /// rc89: when the last rescues began (loop detection, [`RESCUE_LOOP_N`]).
    recent: [f32; 8],
    /// rc89 `/stuck`: when it was last granted (`None`: never).
    pub last_stuck: Option<f32>,
    /// rc96 `/stuck`: where the last one sent the body ([`stuck_plan`]: still there = it did not help).
    pub stuck_to: Option<Vec3>,
    /// rc96 `/stuck`: when it last went to a safe anchor ([`STUCK_ANCHOR_COOLDOWN_S`]).
    pub last_anchor: Option<f32>,
}

/// What the body is doing this frame, for [`FallGuard::step`].
#[derive(Debug, Clone, Copy)]
struct Motion {
    grounded: bool,
    vy: f32,
    /// On foot (not a broom / mount flight / swim).
    walking: bool,
    swimming: bool,
    /// The feet are inside a swim volume (under its surface), or the body swims: a wet spot is
    /// never a safe footing, and pushing without progress here is being stranded.
    in_water: bool,
    /// The owner is pushing a move direction.
    input: bool,
    /// `movement::Stuck` ticks: the walk wants motion the step doesn't deliver.
    stuck_ticks: u16,
}

/// A player held at `feet` until the destination is ready (the last phase of every jump).
#[derive(Component)]
pub struct TpHold {
    pub feet: Vec3,
    pub since: f32,
}

/// Where a console `/tp` came from. A target with no ground at all (a mistyped or wrong-frame
/// coordinate: render-42 L waited 180 s, then free-fell forever) returns the player here
/// instead of releasing them into the void.
#[derive(Component, Clone, Copy)]
pub struct TransitFrom(pub Vec3);

/// Arrival pass: this hold's landing was checked against its pin (`release_held`) at `feet`. A
/// retarget to the landing (`from_seq: Some(seq)`) also makes `sync_transit` start a new jump
/// (a new `seq`) even under 1 m, so the owner re-gates on the landing and answers again.
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct ArrivalRetargeted {
    feet: Vec3,
    from_seq: Option<u32>,
}

/// `OPENHL_ARRIVAL_RETARGET=0`: release from the pin onto the landing as before (the owner's
/// curtain gated on the pin; a landing far below it streamed only after the release).
fn arrival_retarget_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_ARRIVAL_RETARGET").map_or(true, |v| v.trim() != "0"))
}

/// What started a plain [`TpHold`] (absent = a console `/tp`, or the tail of a Floo / dungeon
/// jump, which keeps the kind its first phase had).
#[derive(Component, Clone, Copy)]
pub struct TransitKindTag(pub TransitKind);

/// The owner's last [`TransitReady`].
// `pub(crate)`, not private: `release_held`'s `Query<HeldQuery>` names this type in its public
// signature, and `school::mod`'s `.before(crate::transit::release_held)` needs to name that
// signature from outside this module to order against it.
#[derive(Component, Default)]
pub(crate) struct ClientAck(u32);

/// When this jump's server-side pieces held (logs).
#[derive(Component, Default)]
pub(crate) struct TransitClock {
    started: f32,
    pending_logged: f32,
    /// Transit hardening: last "still waiting only for the client" line.
    ack_logged: f32,
    ground_at: Option<f32>,
    ack_at: Option<f32>,
}

/// A [`CollisionFocus`] at a departing player's destination.
#[derive(Component)]
struct DestFocus(Entity);

#[derive(Resource, Clone, Copy)]
pub struct TransitConfig {
    pub enabled: bool,
}

impl Default for TransitConfig {
    fn default() -> Self {
        TransitConfig { enabled: std::env::var("OPENHL_TRANSIT").map_or(true, |v| v != "0") }
    }
}

pub struct TransitPlugin;

impl Plugin for TransitPlugin {
    fn build(&self, app: &mut App) {
        let cfg = TransitConfig::default();
        if !cfg.enabled {
            info!("transit: OPENHL_TRANSIT=0 (old holds: no departure focus, no client wait, no exact pins)");
        }
        if std::env::var("OPENHL_TRANSIT_DIAG").is_ok_and(|v| v == "1") {
            app.init_resource::<CostDiag>()
                .add_systems(First, diag_frame_start)
                .add_systems(PreUpdate, diag_mark::<0>)
                .add_systems(Update, diag_mark::<1>)
                .add_systems(PostUpdate, diag_mark::<2>)
                .add_systems(Last, diag_frame_end)
                .add_systems(FixedFirst, diag_tick_start)
                .add_systems(FixedLast, diag_tick_end);
        }
        app.insert_resource(cfg)
            .add_systems(FixedUpdate, pin_held)
            .add_systems(FixedPostUpdate, pin_exact.after(PhysicsSystems::Last).run_if(|c: Res<TransitConfig>| c.enabled))
            // After the systems that start / hand over holds, so `Transit` mirrors this frame's.
            .add_systems(Update, (receive_ready, release_held, sync_transit, echo_release, echo_active).chain().after(crate::floo::advance_floo).after(crate::dungeons::advance).after(crate::console))
            // Before `sync_transit`, so a rescue's hold is mirrored to the owner this frame.
            .add_systems(Update, (add_fall_guard, fall_guard).chain().after(release_held).before(sync_transit))
            // rc89: a rescue with no ground in time goes somewhere known good; `/stuck`.
            .add_systems(Update, (escalate_rescues.before(release_held), stuck_requests.after(fall_guard).before(sync_transit)));
    }
}

fn add_fall_guard(mut commands: Commands, q: Query<Entity, (With<ServerPlayer>, Without<FallGuard>)>) {
    for e in &q {
        commands.entity(e).try_insert(FallGuard::default());
    }
}

/// rc89: the bottom of the world under each point, from the regions' bounds: per 64 m column the
/// lowest region over it, else the whole world's lowest ([`KillPlanes::at`]). Built once.
#[derive(Default)]
pub(crate) struct KillPlanes {
    cells: std::collections::HashMap<(i32, i32), f32>,
    lowest: Option<f32>,
}

const KILL_CELL_M: f32 = 64.0;

impl KillPlanes {
    pub(crate) fn new(index: &shared::worldcol::WorldIndex) -> Self {
        let mut k = KillPlanes::default();
        for b in index.regions.iter().filter(|r| !r.is_backdrop()).filter_map(|r| r.bounds) {
            if !(b.0.is_finite() && b.1.is_finite()) {
                continue;
            }
            k.lowest = Some(k.lowest.map_or(b.0.y, |l: f32| l.min(b.0.y)));
            let cell = |v: f32| (v / KILL_CELL_M).floor() as i32;
            let (x0, x1, z0, z1) = (cell(b.0.x), cell(b.1.x), cell(b.0.z), cell(b.1.z));
            // A region over a huge area (a stray bound) adds nothing per cell: the world's lowest covers it.
            if (x1 - x0 + 1) as i64 * (z1 - z0 + 1) as i64 > 4096 {
                continue;
            }
            for x in x0..=x1 {
                for z in z0..=z1 {
                    let e = k.cells.entry((x, z)).or_insert(b.0.y);
                    *e = e.min(b.0.y);
                }
            }
        }
        k
    }

    /// The kill plane under `p` with `margin` below the lowest region there (`None`: no regions).
    pub(crate) fn at(&self, p: Vec3, margin: f32) -> Option<f32> {
        let c = ((p.x / KILL_CELL_M).floor() as i32, (p.z / KILL_CELL_M).floor() as i32);
        self.cells.get(&c).copied().or(self.lowest).map(|y| y - margin)
    }

    /// The whole world's (dungeons: their own frame, nothing finer to go by).
    fn lowest(&self, margin: f32) -> Option<f32> {
        self.lowest.map(|y| y - margin)
    }
}

/// What one frame of a player's movement means for the fall guard.
#[derive(Debug, PartialEq)]
enum FallVerdict {
    Fine,
    /// Probe for any surface under the body.
    Probe,
    /// Out of the world: back to the last safe spot.
    Rescue(&'static str),
}

impl FallGuard {
    /// Advances by `dt` and says what to do (every grounded spot that qualifies is footing).
    #[cfg(test)]
    fn step(&mut self, now: f32, dt: f32, feet: Vec3, m: Motion, floor: Option<f32>) -> FallVerdict {
        self.step_checked(now, dt, feet, m, floor, &mut |_| true)
    }

    /// Advances by `dt` and says what to do. `footing(feet)` checks a candidate footing against the
    /// collision ([`footing_ok`]); it is asked at most every [`SAFE_VERIFY_S`], and only a spot it
    /// accepts becomes the safe footing.
    fn step_checked(&mut self, now: f32, dt: f32, feet: Vec3, m: Motion, floor: Option<f32>, footing: &mut dyn FnMut(Vec3) -> bool) -> FallVerdict {
        let Motion { grounded, vy, walking, swimming, in_water: wet, input, stuck_ticks } = m;
        let in_water = wet || swimming;
        if floor.is_some_and(|f| feet.y < f) {
            return FallVerdict::Rescue("below the world's floor");
        }
        // Progress: did the body get anywhere horizontally over the trailing windows?
        self.sample(now, feet);
        let no_progress = self.moved_over(now, feet, PROGRESS_WINDOW_S).is_some_and(|d| d < PROGRESS_M);
        let wet_dead_end = in_water && self.moved_over(now, feet, WET_WINDOW_S).is_some_and(|d| d < WET_PROGRESS_M);
        if !input {
            self.strand_s = 0.0;
            self.wet_s = 0.0;
            self.stuck_s = 0.0;
        } else {
            // Stuck on foot: the walk wants motion, the unstick keeps trying, nothing moves.
            if walking && stuck_ticks > 0 && no_progress {
                self.stuck_s += dt;
            } else {
                self.stuck_s = 0.0;
            }
            // Stranded far below the last footing (a pit): pushing, nothing under the feet.
            let below = self.safe.is_some_and(|s| feet.y < s.y - STRAND_DROP_M);
            if (walking || swimming) && !grounded && below && no_progress {
                self.strand_s += dt;
            } else {
                self.strand_s = 0.0;
            }
            // Stranded in water (swimming, or walking the bed under the surface): a swimmer against
            // a quay wall and a seabed-walker in a cove are both in a dead end the world has no way
            // out of, whatever height their last dry footing had.
            if wet_dead_end {
                self.wet_s += dt;
            } else {
                self.wet_s = 0.0;
            }
        }
        if self.stuck_s >= STUCK_RESCUE_S {
            return FallVerdict::Rescue("stuck in the world (pushing, not moving, unstick failing)");
        }
        if self.wet_s >= WET_RESCUE_S {
            return FallVerdict::Rescue("stranded in water (pushing, not moving)");
        }
        if self.strand_s >= STRAND_RESCUE_S {
            return FallVerdict::Rescue("stranded far below its last footing (pushing, not moving, nothing underfoot)");
        }
        if !walking {
            self.grounded_s = 0.0;
            self.airborne_s = 0.0;
            return FallVerdict::Fine;
        }
        if grounded {
            self.airborne_s = 0.0;
            self.grounded_s += dt;
            // Standing still on dry ground makes a spot safe; a lake bed, a river bottom or the
            // harbour floor never does (RC23: the seabed a `/tp` released the body on became the
            // footing every later rule measured against).
            if self.grounded_s >= SAFE_AFTER_S && vy.abs() < 1.0 && !in_water && now >= self.next_verify {
                // Collision dungeon-1: grounded is not footing (the capsule's rim on a ledge's lip
                // is grounded with its centre over the void): the spot must check out.
                self.next_verify = now + SAFE_VERIFY_S;
                if footing(feet) {
                    self.record_footing(feet);
                }
            }
            return FallVerdict::Fine;
        }
        self.grounded_s = 0.0;
        // Only real falling counts (a jump's rise, a hover or a ride never does).
        if vy < -1.0 {
            self.airborne_s += dt;
        } else {
            self.airborne_s = 0.0;
        }
        if self.airborne_s >= FALL_RESCUE_S.get() {
            return FallVerdict::Rescue("airborne too long");
        }
        // rc93: falling by the controller's account (no ground, gravity running) while the feet
        // stay where they were: the body is held in the air by geometry (wedged in a stair, on a
        // lip the ground probe rejects). A real fall, jump or slide moves metres in that time.
        let held = HELD_RESCUE_S.get();
        if held > 0.0 && self.airborne_s >= held && self.moved3_over(now, feet, held.min(TRAIL_S - 2.0 * TRAIL_SAMPLE_S)).is_some_and(|d| d < HELD_M) {
            return FallVerdict::Rescue("held in the air (falling, not moving)");
        }
        if self.airborne_s >= VOID_FALL_S && vy < VOID_FALL_VY && now >= self.next_probe {
            self.next_probe = now + 0.25;
            return FallVerdict::Probe;
        }
        FallVerdict::Fine
    }

    /// Records `feet` as the safe footing. The previous footing is the last one at least 2 m from
    /// it: from before a step of 2 m or more (a drop), else the one [`Self::walked_from`] 2 m back
    /// along the walk (it used to stay wherever the last 2 m step was, however long ago). rc174:
    /// footings from before a journey ([`Self::journeyed`]) are forgotten: the Grand Staircase
    /// Tower floo arrival walked 1.8 m into an overhang, its latest footing was right there, and
    /// the rescue went to the previous one, 64 m back in Ravenclaw Tower where the `/tp` started.
    fn record_footing(&mut self, feet: Vec3) {
        if std::mem::take(&mut self.journeyed) {
            self.safe = None;
            self.prev_safe = None;
            self.walked_from = None;
        }
        match self.safe {
            Some(s) if s.distance(feet) >= 2.0 => {
                self.prev_safe = Some(s);
                self.walked_from = None;
            }
            Some(s) => {
                let from = *self.walked_from.get_or_insert(s);
                if from.distance(feet) >= 2.0 {
                    self.prev_safe = Some(from);
                    self.walked_from = Some(s);
                }
            }
            None => {}
        }
        self.safe = Some(feet);
    }

    fn reset_fall(&mut self) {
        self.airborne_s = 0.0;
        self.grounded_s = 0.0;
        self.strand_s = 0.0;
        self.wet_s = 0.0;
        self.stuck_s = 0.0;
        self.solid_s = 0.0;
        self.trail_len = 0;
    }

    /// rc89: records a rescue starting at `now`; true when it is the [`RESCUE_LOOP_N`]th within a
    /// minute (the footing keeps failing: time for somewhere known good).
    fn note_rescue(&mut self, now: f32) -> bool {
        self.recent.rotate_right(1);
        self.recent[0] = now;
        let n = RESCUE_LOOP_N.get().clamp(2, self.recent.len() as u32) as usize;
        self.recent[..n].iter().all(|&t| t > 0.0 && now - t <= 60.0)
    }

    /// rc89: whether a save now should write the last safe footing instead of the body: falling on
    /// foot for a while, or below the kill plane.
    fn unsafe_to_save(&self, feet: Vec3, kill_plane: Option<f32>) -> bool {
        self.airborne_s >= SAVE_AIRBORNE_S || kill_plane.is_some_and(|k| feet.y < k)
    }

    /// Records the feet in the trail once per [`TRAIL_SAMPLE_S`] (the oldest sample drops off).
    fn sample(&mut self, now: f32, feet: Vec3) {
        let n = self.trail_len as usize;
        if n > 0 && now - self.trail[n - 1].0 < TRAIL_SAMPLE_S {
            return;
        }
        if n == TRAIL_N {
            self.trail.copy_within(1.., 0);
            self.trail[TRAIL_N - 1] = (now, feet);
        } else {
            self.trail[n] = (now, feet);
            self.trail_len += 1;
        }
    }

    /// Horizontal distance (m) from where the feet were `window` s ago (the newest sample at least
    /// that old, so between `window` and `window` + [`TRAIL_SAMPLE_S`]) to `feet`; `None` while the
    /// trail does not reach back that far (a fresh guard, or just after a hold).
    fn moved_over(&self, now: f32, feet: Vec3, window: f32) -> Option<f32> {
        let n = self.trail_len as usize;
        self.trail[..n].iter().rev().find(|(t, _)| now - t >= window).map(|(_, p)| Vec2::new(feet.x - p.x, feet.z - p.z).length())
    }

    /// [`Self::moved_over`] in 3D (rc93 held guard: a fall moves down, a wedged body moves nowhere).
    fn moved3_over(&self, now: f32, feet: Vec3, window: f32) -> Option<f32> {
        let n = self.trail_len as usize;
        self.trail[..n].iter().rev().find(|(t, _)| now - t >= window).map(|(_, p)| p.distance(feet))
    }

    /// Drops a footing that turns out to be under water. The water volumes arrive a little after
    /// the ground does (the server scans a region's `water.json` at 1 Hz once a body is near, and a
    /// direct world materialises the file first), so a body released onto a lake bed can stand
    /// there "dry" for a moment and record it; once the volume is known, that footing is void.
    fn forget_wet_footing(&mut self, wet: &dyn Fn(Vec3) -> bool) {
        if self.safe.is_some_and(|s| wet(s)) {
            self.safe = self.prev_safe.take().filter(|p| !wet(*p));
        } else if self.prev_safe.is_some_and(|p| wet(p)) {
            self.prev_safe = None;
        }
    }

    /// Where a rescue from `feet` goes: the last footing at least [`RESCUE_MIN_M`] away, else the
    /// one before it, else whatever footing there is (`None`: no footing in this world).
    fn rescue_target(&self, feet: Vec3) -> Option<Vec3> {
        let far = |s: &Vec3| s.distance(feet) >= RESCUE_MIN_M;
        self.safe.filter(far).or(self.prev_safe.filter(far)).or(self.safe)
    }

    /// Collision dungeon-1: [`Self::rescue_target`]'s candidates in the same order, each re-checked
    /// against the collision loaded now (`footing`, [`footing_ok`]): a footing recorded earlier can
    /// have lost its floor since (a door or lift that moved, a region rebuilt). `None`: none holds.
    fn rescue_target_checked(&self, feet: Vec3, footing: &mut dyn FnMut(Vec3) -> bool) -> Option<Vec3> {
        let far = |s: &Vec3| s.distance(feet) >= RESCUE_MIN_M;
        [self.safe.filter(far), self.prev_safe.filter(far), self.safe].into_iter().flatten().find(|&c| footing(c))
    }
}

type FallQuery<'a> = (
    Entity,
    Option<&'a PlayerName>,
    &'a Position,
    &'a shared::movement::Locomotion,
    Option<&'a CollisionLayers>,
    &'a mut FallGuard,
    (Has<TpHold>, Has<crate::floo::FlooHold>, Has<crate::dungeons::DungeonHold>),
    &'a ServerPlayer,
    Option<&'a shared::net::PlayerWorld>,
    (Option<&'a shared::PlayerInput>, Option<&'a shared::movement::Stuck>, Option<&'a mut crate::persist::Persisted>),
);

/// rc89 inside-solid test: the standing capsule ([`shared::worldcol::standing_capsule`], a skin inside the
/// movement capsule) centred where the body is, `centre`. rc174: it was centred 5 cm higher, where a released body
/// floats ([`shared::worldcol::capsule_hit`]), so a body the walk had stopped with its head against an overhang
/// (the Grand Staircase Tower floo arrival, 1.8 m on) was "inside solid geometry" after 2 s and rescued.
fn body_inside(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, centre: Vec3) -> Option<Entity> {
    let (shape, _) = shared::worldcol::standing_capsule(centre);
    let mut hit = None;
    spatial.shape_intersections_callback(&shape, centre, Quat::IDENTITY, filter, |e| {
        if !ignore(e) {
            hit = Some(e);
        }
        hit.is_none()
    });
    hit
}

/// A stable tag for a player's world (the Overland or one dungeon).
fn world_tag(w: Option<&shared::net::PlayerWorld>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    w.cloned().unwrap_or_default().hash(&mut h);
    h.finish() | 1
}

/// Where a rescue goes without a safe footing in this world: a dungeon's arrival spot (every
/// world's `player_start` is its origin, `dungeons::advance`); in the Overland (rc89) the nearest
/// Floo flame to `near` whose ground is in (`ready`), else the spawn (kept loaded from boot).
pub(crate) fn fallback_footing(w: Option<&shared::net::PlayerWorld>, spawn: Option<Vec3>, floo: &[crate::floo::FlooPoint], near: Vec3, ready: &dyn Fn(Vec3) -> bool) -> Vec3 {
    match w {
        Some(shared::net::PlayerWorld::Dungeon(_)) => Vec3::ZERO,
        _ => floo
            .iter()
            .map(|p| p.pos)
            .filter(|p| p.is_finite() && ready(*p))
            .min_by(|a, b| a.distance_squared(near).total_cmp(&b.distance_squared(near)))
            .unwrap_or(spawn.unwrap_or(Vec3::ZERO)),
    }
}

/// rc149: [`fallback_footing`] with a dungeon's own arrival spot (`dungeons::DungeonInstances::arrival_of`) in place
/// of its raw origin, which has no floor in the worlds whose arrival had to move. `OPENHL_DUNGEON_RESUME_FLOOR=0`: the
/// origin (rc148).
fn world_fallback(w: Option<&shared::net::PlayerWorld>, dungeons: Option<&crate::dungeons::DungeonInstances>, spawn: Option<Vec3>, floo: &[crate::floo::FlooPoint], near: Vec3, ready: &dyn Fn(Vec3) -> bool) -> Vec3 {
    dungeon_arrival(w, dungeons).unwrap_or_else(|| fallback_footing(w, spawn, floo, near, ready))
}

/// rc149: a dungeon's arrival spot for a body in it (`None` in the Overland, or with `OPENHL_DUNGEON_RESUME_FLOOR=0`).
fn dungeon_arrival(w: Option<&shared::net::PlayerWorld>, dungeons: Option<&crate::dungeons::DungeonInstances>) -> Option<Vec3> {
    match (w, dungeons) {
        (Some(shared::net::PlayerWorld::Dungeon(k)), Some(d)) if shared::social::env_on("OPENHL_DUNGEON_RESUME_FLOOR") => Some(d.arrival_of(k)),
        _ => None,
    }
}

/// Server-authoritative fall-through recovery (stab-1). Records each player's last safe footing;
/// a body below the kill plane under it ([`KillPlanes`], rc89), falling with nothing at all under
/// it, airborne on foot for [`FALL_RESCUE_S`], or (rc89) standing inside world geometry for
/// [`INSIDE_SOLID_S`] is put back there through the ordinary travel hold ([`begin`]): the server
/// pins the body, the owner's prediction pins its copy to the same `Transit` pin (no rollback), and
/// the release lands it on the ground once the colliders are in, exactly like a `/tp`. rc89: while
/// the body is unsafe its saves write the last safe footing (`persist::Persisted::save_feet`).
fn fall_guard(
    mut commands: Commands,
    time: Res<Time>,
    wc: Option<Res<WorldCollision>>,
    settings: Option<Res<crate::ServerSettings>>,
    floo_points: Option<Res<crate::floo::FlooPoints>>,
    water: Option<Res<shared::flight::WaterVolumes>>,
    spatial: SpatialQuery,
    non_blocking: Query<(), NonBlocking>,
    mut planes: Local<Option<KillPlanes>>,
    mut q: Query<FallQuery, With<ServerPlayer>>,
    dungeons: Option<Res<crate::dungeons::DungeonInstances>>,
    names: Query<&Name>,
) {
    let planes = planes.get_or_insert_with(|| wc.as_deref().map(|wc| KillPlanes::new(&wc.index)).unwrap_or_default());
    let margin = KILL_PLANE_MARGIN_M.get();
    let (now, dt) = (time.elapsed_secs(), time.delta_secs());
    // Feet under a swim volume's surface (the Overland's lakes, rivers and the harbour; a dungeon
    // has none): never footing, and a dead end there is being stranded.
    let wet = |p: Vec3| water.as_ref().is_some_and(|w| w.0.iter().any(|v| v.contains(p) && p.y < v.surface_y));
    for (e, name, pos, loco, layers, mut g, (tp, floo, dungeon), sp, world, (input, stuck, persisted)) in &mut q {
        // Gameplay v8: a footing from another world is no footing here (G42: a fall in a dungeon
        // was "rescued" to its Overland entrance's coordinates inside the dungeon's world, which
        // has no ground there: an endless rescue loop).
        let tag = world_tag(world);
        if g.world != tag {
            g.world = tag;
            g.safe = None;
            g.prev_safe = None;
            g.walked_from = None;
        }
        let overland = world.is_none_or(|w| matches!(w, shared::net::PlayerWorld::Overland));
        if overland {
            g.forget_wet_footing(&wet);
        }
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        // The kill plane under the body (rc89: per column in the Overland; a dungeon's own frame
        // keeps the whole world's lowest, as before).
        let floor = if overland { planes.at(feet, margin) } else { planes.lowest(margin) };
        // Saves while the body is somewhere unsafe write its last safe footing (rc89).
        if let Some(mut p) = persisted {
            let want = if g.unsafe_to_save(feet, floor) || tp { g.safe.map(|s| (s, world.cloned().unwrap_or_default())) } else { None };
            if p.save_feet != want {
                p.save_feet = want;
            }
        }
        if tp || floo || dungeon || !sp.placed || loco.seated {
            g.journeyed |= tp || floo || dungeon;
            g.reset_fall();
            continue;
        }
        let walking = matches!(loco.mode, shared::flight::MoveMode::Ground | shared::flight::MoveMode::MountGround);
        let motion = Motion {
            grounded: loco.grounded,
            vy: loco.vertical_speed,
            walking,
            swimming: matches!(loco.mode, shared::flight::MoveMode::Swim),
            in_water: overland && wet(feet),
            input: input.is_some_and(|i| i.world_move().length_squared() > INPUT_HELD_SQ),
            stuck_ticks: stuck.map_or(0, |s| s.ticks),
        };
        let mut filter = SpatialQueryFilter::from_excluded_entities([e]);
        if let Some(l) = layers {
            // Not HL's invisible blockers (any world's: they filter by world, not membership).
            filter = filter.with_mask(crate::dungeons::query_mask(l));
        }
        let ignore = |x: Entity| x == e || non_blocking.contains(x);
        let check = footing_check_enabled();
        let mut footing = |p: Vec3| !check || footing_ok(&spatial, &filter, &ignore, p);
        let mut verdict = g.step_checked(now, dt, feet, motion, floor, &mut footing);
        // rc89: inside solid geometry (a wall, under a floor that loaded around the body): the
        // standing capsule overlaps the world for INSIDE_SOLID_S.
        let solid_limit = INSIDE_SOLID_S.get();
        if verdict == FallVerdict::Fine && walking && solid_limit > 0.0 && now >= g.next_solid {
            let since = if g.next_solid > 0.0 { now - (g.next_solid - SOLID_CHECK_S) } else { 0.0 };
            g.next_solid = now + SOLID_CHECK_S;
            if let Some(inside) = body_inside(&spatial, &filter, &ignore, pos.0) {
                g.solid_s += since.clamp(0.0, 1.0);
                if g.solid_s >= solid_limit {
                    verdict = FallVerdict::Rescue("inside solid geometry");
                    // rc150: what it is inside (Cav_Dungeon_06's arrival rescue loop named nothing).
                    info!("fall guard: {}'s standing capsule at ({:.2}, {:.2}, {:.2}) overlaps {inside:?} {}", name.map_or("<player>", |n| n.0.as_str()), feet.x, feet.y, feet.z, names.get(inside).map_or("(unnamed)", |n| n.as_str()));
                }
            } else {
                g.solid_s = 0.0;
            }
        }
        let reason = match verdict {
            FallVerdict::Fine => continue,
            FallVerdict::Rescue(r) => r,
            FallVerdict::Probe => {
                if spatial.cast_ray(pos.0, Dir3::NEG_Y, VOID_RAY_M, true, &filter).is_some() {
                    continue;
                }
                "falling with no surface under it"
            }
        };
        let spawn = settings.as_ref().map(|s| s.spawn.0);
        let floo_list = floo_points.as_ref().map_or(&[][..], |f| f.0.as_slice());
        let ground_in = |p: Vec3| wc.as_ref().is_none_or(|wc| wc.ground_ready(p));
        // rc89: the same footing failing again and again (a rescue loop) goes somewhere known good.
        let looping = g.note_rescue(now);
        // Collision dungeon-1: the footing re-checked against the collision as it is now; failing
        // that, the nearest checked footing around it (the hold's own clearance search), and only
        // then the footing unchecked (its region may simply not be in yet: the release waits for it).
        let back = if looping {
            None
        } else {
            g.rescue_target_checked(feet, &mut footing)
                .or_else(|| {
                    let near = g.rescue_target(feet)?;
                    match nearest_footing(&spatial, &filter, &ignore, near, &|_| false) {
                        Placement::Moved { feet: to, .. } => Some(to),
                        _ => None,
                    }
                })
                .or_else(|| g.rescue_target(feet))
        };
        let (back, to_what) = match back {
            Some(b) => (b, "its last safe footing"),
            None => (
                world_fallback(world, dungeons.as_deref(), spawn, floo_list, feet, &ground_in),
                if looping { "the nearest Floo flame / the spawn (rescue loop)" } else { "the nearest Floo flame / the spawn (no safe footing)" },
            ),
        };
        // rc150: never back to the spot it is being rescued from (the loop).
        let back = match away_from_rescue(&spatial, &filter, &ignore, back, Some(feet)) {
            Some(a) => {
                info!("fall guard: rescue target ({:.2}, {:.2}, {:.2}) is where the body is; nearest other footing ({:.2}, {:.2}, {:.2})", back.x, back.y, back.z, a.x, a.y, a.z);
                a
            }
            None => back,
        };
        g.rescues += 1;
        g.reset_fall();
        warn!(
            "fall guard: {} at ({:.1}, {:.1}, {:.1}) {reason} (vy {:.1}); back to {to_what} ({:.1}, {:.1}, {:.1}) (rescue #{})",
            name.map_or("<player>", |n| n.0.as_str()),
            feet.x,
            feet.y,
            feet.z,
            loco.vertical_speed,
            back.x,
            back.y,
            back.z,
            g.rescues
        );
        // Collision dungeon-1: a rescue, not a journey (the owner's client showed "Travelling..."
        // and the Hogsmeade loading art for a 10 m step back): `TransitKind::Rescue`.
        begin(&mut commands, e, back, TransitKind::Rescue, now);
        commands.entity(e).try_insert((TransitFrom(back), RescuedFrom(feet)));
    }
}

/// rc89: this rescue already went to a fallback (once per rescue).
#[derive(Component)]
pub(crate) struct RescueEscalated;

/// rc89: a rescue whose ground is still not in after [`RESCUE_GROUND_WAIT_S`] goes to the nearest
/// Floo flame whose ground is in, else the spawn (kept loaded from boot). The owner's live rescue
/// on 2026-11-16 waited the full 170 s "building" timeout for collision that never came, was
/// released into the void, fell, and was rescued to the same spot again.
fn escalate_rescues(
    mut commands: Commands,
    time: Res<Time>,
    wc: Option<Res<WorldCollision>>,
    settings: Option<Res<crate::ServerSettings>>,
    floo_points: Option<Res<crate::floo::FlooPoints>>,
    q: Query<(Entity, Option<&PlayerName>, &TpHold, &TransitKindTag, Option<&shared::net::PlayerWorld>), Without<RescueEscalated>>,
    dungeons: Option<Res<crate::dungeons::DungeonInstances>>,
) {
    let now = time.elapsed_secs();
    let Some(wc) = wc else { return };
    for (e, name, hold, kind, world) in &q {
        let overland = overland_ground(world, Some(kind.0));
        if kind.0 != TransitKind::Rescue || now - hold.since < RESCUE_GROUND_WAIT_S.get() || hold_ground_ready(Some(&wc), dungeons.as_deref(), world, overland, hold.feet) {
            continue;
        }
        let floo = floo_points.as_ref().map_or(&[][..], |f| f.0.as_slice());
        let to = world_fallback(world, dungeons.as_deref(), settings.as_ref().map(|s| s.spawn.0), floo, hold.feet, &|p| wc.ground_ready(p));
        let mut ec = commands.entity(e);
        ec.insert(RescueEscalated);
        if to.distance(hold.feet) < 1.0 {
            continue;
        }
        warn!(
            "fall guard: {}'s rescue to ({:.1}, {:.1}, {:.1}) still has no ground after {:.0} s ({}); to ({:.1}, {:.1}, {:.1}) instead",
            name.map_or("<player>", |n| n.0.as_str()),
            hold.feet.x,
            hold.feet.y,
            hold.feet.z,
            now - hold.since,
            wc.ground_pending(hold.feet).join(", "),
            to.x,
            to.y,
            to.z
        );
        ec.insert((TpHold { feet: to, since: now }, TransitFrom(to)));
    }
}

/// rc89 `/stuck` requests from chat (`plugins` routes the line here, [`intercept_stuck`]).
static STUCK_QUEUE: std::sync::Mutex<Vec<Entity>> = std::sync::Mutex::new(Vec::new());

/// rc89: a player's `/stuck` (their link entity): queued for [`stuck_requests`]. True when the line
/// is `/stuck` (consumed).
pub fn intercept_stuck(link: Entity, line: &str) -> bool {
    if !line.trim().eq_ignore_ascii_case("/stuck") {
        return false;
    }
    STUCK_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(link);
    true
}

/// One `/stuck` as [`stuck_plan`] judges it.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct StuckAsk {
    pub now: f32,
    pub feet: Vec3,
    /// When the last `/stuck` was granted, where it sent the body, and when one last went to an anchor.
    pub last: Option<f32>,
    pub last_to: Option<Vec3>,
    pub last_anchor: Option<f32>,
    /// Already travelling (any hold) or not placed yet.
    pub held: bool,
    pub in_combat: bool,
    /// Caught at curfew, escorted or in detention.
    pub curfew: bool,
    pub cursed: bool,
    pub duel: bool,
}

/// Where a granted `/stuck` goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StuckPlan {
    /// The last safe footing (rc89).
    Footing,
    /// rc96: a safe anchor ([`safe_anchor`]): the footing did not help.
    Anchor,
}

/// rc96: why a `/stuck` to a safe anchor is refused now, if it is (the fast-travel rules: no fight,
/// no curse, no duel, once per [`STUCK_ANCHOR_COOLDOWN_S`]).
pub(crate) fn anchor_refusal(a: &StuckAsk) -> Option<String> {
    if a.in_combat {
        return Some("Not in the middle of a fight.".into());
    }
    if a.cursed {
        return Some("Not while you are cursed.".into());
    }
    if a.duel {
        return Some("Not during a duel.".into());
    }
    let cd = STUCK_ANCHOR_COOLDOWN_S.get();
    if let Some(t) = a.last_anchor
        && a.now - t < cd
    {
        return Some(format!("Still stuck? /stuck can take you to safety in {:.0} s.", (cd - (a.now - t)).ceil()));
    }
    None
}

/// rc96: the second `/stuck` within [`STUCK_ANCHOR_WINDOW_S`] of the first, from within
/// [`STUCK_ANCHOR_NEAR_M`] of where the first put the body: the footing did not help.
fn footing_failed(a: &StuckAsk) -> bool {
    let window = STUCK_ANCHOR_WINDOW_S.get();
    window > 0.0 && a.last.is_some_and(|t| a.now - t <= window) && a.last_to.is_some_and(|p| p.distance(a.feet) <= STUCK_ANCHOR_NEAR_M.get())
}

/// What a `/stuck` does ([`stuck_requests`]): back to the last safe footing (rc89, once per
/// [`STUCK_COOLDOWN_S`]); rc96: asked again while still where the last one left them, a safe anchor
/// (its own cooldown and refusals, [`anchor_refusal`]; the footing's cooldown does not apply).
/// `Err`: refused, with the line the player sees.
pub(crate) fn stuck_plan(a: &StuckAsk) -> Result<StuckPlan, String> {
    if a.held {
        return Err("You are already on your way.".into());
    }
    if a.curfew {
        return Err("Not while you are caught out after curfew or in detention.".into());
    }
    if a.in_combat {
        return Err("Not in the middle of a fight.".into());
    }
    if footing_failed(a) {
        return anchor_refusal(a).map_or(Ok(StuckPlan::Anchor), Err);
    }
    let cd = STUCK_COOLDOWN_S.get();
    if let Some(t) = a.last
        && a.now - t < cd
    {
        return Err(format!("You can use /stuck again in {:.0} s.", (cd - (a.now - t)).ceil()));
    }
    Ok(StuckPlan::Footing)
}

/// rc96: the safe anchor a `/stuck` goes to when the footing failed. In a dungeon its arrival spot
/// (rc150: the fall rescue's [`dungeon_arrival`], not the world's raw origin); in the Overland the player's own
/// common-room flame, else the nearest always-loaded anchor (`joinwarm`: the spawn and the common rooms), else the spawn.
pub(crate) fn safe_anchor(
    w: Option<&shared::net::PlayerWorld>,
    dungeons: Option<&crate::dungeons::DungeonInstances>,
    house: Option<shared::appearance::House>,
    floo: &[crate::floo::FlooPoint],
    warm: &[(String, Vec3)],
    spawn: Option<Vec3>,
    near: Vec3,
) -> Vec3 {
    if matches!(w, Some(shared::net::PlayerWorld::Dungeon(_))) {
        return dungeon_arrival(w, dungeons).unwrap_or(Vec3::ZERO);
    }
    let home = house.and_then(|h| floo.iter().find(|p| p.name == crate::floo::common_room_of(h))).map(|p| p.pos).filter(|p| p.is_finite());
    home.or_else(|| warm.iter().map(|(_, p)| *p).filter(|p| p.is_finite()).min_by(|a, b| a.distance_squared(near).total_cmp(&b.distance_squared(near))))
        .unwrap_or(spawn.unwrap_or(Vec3::ZERO))
}

/// rc96: a dead-end pocket at `feet`: its walkable floor (`nav::Fill`, the NPCs' step rules) ends
/// within `escape_m` and holds at most `cap` cells. Unloaded collision, a budget run out or an
/// unknown answer is never a pocket.
fn is_pocket(spatial: &SpatialQuery, filter: &SpatialQueryFilter, feet: Vec3, escape_m: f32, loaded: impl FnMut(Vec3) -> bool) -> bool {
    if escape_m <= 0.0 {
        return false;
    }
    // A disc of `escape_m` holds about pi r^2 / 0.25 cells; anything near that is no pocket.
    let cap = ((escape_m / crate::nav::CELL).powi(2) * 3.2) as usize;
    let mut cache = crate::nav::NavCache::default();
    let mut fill = crate::nav::Fill::new(feet, feet, escape_m, cap);
    matches!(fill.step(&mut cache, spatial, filter, cap + 8, |_, _| false, loaded), Some(crate::nav::FillEnd::Enclosed(_)))
}

type StuckQuery<'a> = (
    Entity,
    &'a PlayerName,
    &'a ServerPlayer,
    &'a Position,
    &'a mut FallGuard,
    Option<&'a CollisionLayers>,
    Option<&'a shared::net::PlayerWorld>,
    Option<&'a shared::combat::CombatState>,
    (Has<TpHold>, Has<crate::floo::FlooHold>, Has<crate::dungeons::DungeonHold>, Has<crate::school::curfew::Escort>),
    (Option<&'a shared::appearance::Appearance>, Option<&'a shared::combat::PlayerId>),
);

/// rc96: the places a `/stuck` may end at besides the footing ([`safe_anchor`]).
#[derive(bevy::ecs::system::SystemParam)]
struct StuckAnchors<'w> {
    settings: Option<Res<'w, crate::ServerSettings>>,
    floo_points: Option<Res<'w, crate::floo::FlooPoints>>,
    prewarm: Option<Res<'w, crate::joinwarm::Prewarm>>,
    duels: Option<Res<'w, crate::groups::duels::Duels>>,
    dungeons: Option<Res<'w, crate::dungeons::DungeonInstances>>,
}

/// rc89 `/stuck`: the same return to the last safe footing a fall rescue makes (checked against the
/// collision now, else the nearest footing around it, else the nearest loaded Floo flame / the
/// spawn), at most once per [`STUCK_COOLDOWN_S`], refused in a fight ([`STUCK_COMBAT_S`] since the
/// last hit, or knocked out) and while caught at curfew / escorted / in detention. rc96: asked again
/// while still where the last one left them ([`stuck_plan`]), or when the footing is a dead-end
/// pocket ([`STUCK_POCKET_M`]), it goes to a safe anchor ([`safe_anchor`]) through the same hold.
fn stuck_requests(
    mut commands: Commands,
    time: Res<Time>,
    timeline: Option<Res<lightyear::prelude::LocalTimeline>>,
    wc: Option<Res<WorldCollision>>,
    anchors: StuckAnchors,
    curfew: Option<Res<crate::school::curfew::Curfew>>,
    spatial: SpatialQuery,
    non_blocking: Query<(), NonBlocking>,
    mut players: Query<StuckQuery, With<ServerPlayer>>,
    mut links: Query<&mut lightyear::prelude::MessageSender<shared::net::ServerNotice>>,
) {
    let reqs = std::mem::take(&mut *STUCK_QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    if reqs.is_empty() {
        return;
    }
    let now = time.elapsed_secs();
    let tick = timeline.as_ref().map_or(0, |t| t.tick().0);
    let bodies: Vec<Entity> = players.iter().map(|p| p.0).collect();
    let spawn = anchors.settings.as_ref().map(|s| s.spawn.0);
    let floo_list = anchors.floo_points.as_ref().map_or(&[][..], |f| f.0.as_slice());
    let warm = anchors.prewarm.as_ref().map_or(&[][..], |p| p.points.as_slice());
    let ground_in = |p: Vec3| wc.as_ref().is_none_or(|wc| wc.ground_ready(p));
    for link in reqs {
        let Some((e, name, sp, pos, mut g, layers, world, combat, (tp, floo, dungeon, escort), (look, pid))) = players.iter_mut().find(|p| p.2.link == link) else { continue };
        let feet = pos.0 - Vec3::Y * FLOAT_HEIGHT;
        let ask = StuckAsk {
            now,
            feet,
            last: g.last_stuck,
            last_to: g.stuck_to,
            last_anchor: g.last_anchor,
            held: tp || floo || dungeon || !sp.placed,
            in_combat: combat.is_some_and(|c| c.ko_until > tick || (c.last_hit > 0 && tick.saturating_sub(c.last_hit) < shared::combat::ticks(STUCK_COMBAT_S.get()))),
            curfew: escort || curfew.as_ref().is_some_and(|c| c.catching_player(e) || c.detention_of(e).is_some()),
            cursed: combat.is_some_and(|c| c.curse_until > tick),
            duel: pid.is_some_and(|id| anchors.duels.as_ref().is_some_and(|d| d.duel_of(id.0).is_some())),
        };
        let reply = match stuck_plan(&ask) {
            Err(why) => why,
            Ok(plan) => {
                let mut filter = SpatialQueryFilter::from_excluded_entities([e]);
                if let Some(l) = layers {
                    filter = filter.with_mask(crate::dungeons::query_mask(l));
                }
                let ignore = |x: Entity| x == e || non_blocking.contains(x);
                let check = footing_check_enabled();
                let mut footing = |p: Vec3| !check || footing_ok(&spatial, &filter, &ignore, p);
                let mut anchor_why = (plan == StuckPlan::Anchor).then_some("still stuck after the last /stuck");
                let mut back = None;
                let mut fill_ms = 0.0;
                if anchor_why.is_none() {
                    let to = g
                        .rescue_target_checked(feet, &mut footing)
                        .or_else(|| match g.rescue_target(feet).map(|n| nearest_footing(&spatial, &filter, &ignore, n, &|_| false)) {
                            Some(Placement::Moved { feet: to, .. }) => Some(to),
                            _ => None,
                        })
                        .unwrap_or_else(|| world_fallback(world, anchors.dungeons.as_deref(), spawn, floo_list, feet, &ground_in));
                    // rc96: a footing in a dead-end pocket is no way out (other bodies never wall it).
                    let fill_filter = SpatialQueryFilter::from_excluded_entities(bodies.iter().copied()).with_mask(filter.mask);
                    let t0 = std::time::Instant::now();
                    // rc156: a dungeon's floor is its instance's (built whole), not the Overland's streamed regions.
                    let loaded = |p: Vec3| !crate::dungeons::overland_eye(world) || ground_in(p);
                    let pocket = anchor_refusal(&ask).is_none() && is_pocket(&spatial, &fill_filter, to, STUCK_POCKET_M.get(), loaded);
                    fill_ms = t0.elapsed().as_secs_f32() * 1000.0;
                    if pocket {
                        anchor_why = Some("its footing is a dead-end pocket");
                    } else {
                        back = Some(to);
                    }
                }
                let house = look.map(|l| l.house);
                let (to, text) = match back {
                    Some(to) => (to, "Back to the last safe ground."),
                    None => {
                        g.last_anchor = Some(now);
                        (safe_anchor(world, anchors.dungeons.as_deref(), house, floo_list, warm, spawn, feet), "Taken somewhere safe.")
                    }
                };
                g.last_stuck = Some(now);
                g.stuck_to = Some(to);
                g.rescues += 1;
                g.reset_fall();
                match anchor_why {
                    Some(why) => warn!("stuck: {} at ({:.1}, {:.1}, {:.1}) asked, {why}; to a safe anchor ({:.1}, {:.1}, {:.1}) (fill {fill_ms:.2} ms)", name.0, feet.x, feet.y, feet.z, to.x, to.y, to.z),
                    None => warn!("stuck: {} at ({:.1}, {:.1}, {:.1}) asked; back to ({:.1}, {:.1}, {:.1}) (fill {fill_ms:.2} ms)", name.0, feet.x, feet.y, feet.z, to.x, to.y, to.z),
                }
                begin(&mut commands, e, to, TransitKind::Rescue, now);
                commands.entity(e).try_insert(TransitFrom(to));
                text.into()
            }
        };
        if let Ok(mut tx) = links.get_mut(link) {
            tx.send::<shared::net::ReliableChannel>(shared::net::ServerNotice { text: reply, kicked: false });
        }
    }
}

/// Collision dungeon-1: the nearest standing pose on walkable ground, supported and with room for
/// the capsule, within [`CLEAR_SEARCH_RADIUS_M`] of `at` (`at` itself counts only when it
/// passes too): [`shared::worldcol::search_clear_feet`] with the spot at `at` treated as taken
/// unless it is a real footing.
/// `taken(feet)`: another player stands (or is about to land) there ([`Taken`]).
fn nearest_footing(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, at: Vec3, taken: &dyn Fn(Vec3) -> bool) -> Placement {
    if !taken(at) && footing_ok(spatial, filter, ignore, at) {
        return Placement::Clear;
    }
    shared::worldcol::search_clear_feet(
        at,
        CLEAR_SEARCH_RADIUS_M,
        |x, z, y| shared::worldcol::column_floors(spatial, filter, ignore, x, z, y),
        |feet| feet == at || taken(feet) || shared::worldcol::standing_blocked(spatial, filter, ignore, feet),
        |feet| footing_ok(spatial, filter, ignore, feet),
    )
}

/// [`shared::worldcol::clear_feet`] with the spots other players hold counted as blocked (`taken`).
fn clear_spot(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, landing: Vec3, taken: &dyn Fn(Vec3) -> bool) -> Placement {
    shared::worldcol::search_clear_feet(
        landing,
        CLEAR_SEARCH_RADIUS_M,
        |x, z, y| shared::worldcol::column_floors(spatial, filter, ignore, x, z, y),
        |feet| taken(feet) || shared::worldcol::standing_blocked(spatial, filter, ignore, feet),
        |feet| shared::worldcol::supported(spatial, filter, ignore, feet),
    )
}

/// Two players' feet closer than this (horizontal m) stand inside each other: two capsules and a margin.
const PLAYER_SPACING_M: f32 = 2.0 * shared::movement::CAPSULE_RADIUS + 0.1;

/// Trailer shoot (2026-12-01): where every player stands, or is held to land, while holds are placed. Players pass
/// through each other (`NonBlocking`), so the clearance search alone put two `/tp`s 1.6 m apart onto one free spot
/// 0.18 m apart, standing inside each other. A placement now treats these spots as blocked, and claims its own.
#[derive(Default, Debug)]
pub(crate) struct Taken(Vec<(Entity, Vec3)>);

impl Taken {
    /// Whether a body other than `me` stands at (or lands on) `feet`.
    pub(crate) fn by_other(&self, me: Entity, feet: Vec3) -> bool {
        self.0.iter().any(|(o, p)| *o != me && Vec2::new(p.x - feet.x, p.z - feet.z).length() < PLAYER_SPACING_M && (p.y - feet.y).abs() < shared::movement::COLLIDER_HEIGHT)
    }

    /// `me` stands at `feet` from now on.
    pub(crate) fn claim(&mut self, me: Entity, feet: Vec3) {
        self.0.retain(|(o, _)| *o != me);
        self.0.push((me, feet));
    }
}

/// Why a body cannot stand at `feet` (for the placement log): another player is there, the capsule overlaps
/// something (`what` names it), or the floor under it does not carry it.
fn unstandable_why(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3, taken: bool, what: &dyn Fn(Entity) -> String) -> String {
    if taken {
        return "another player stands there".into();
    }
    if let Some(e) = shared::worldcol::capsule_hit(spatial, filter, ignore, feet) {
        return format!("the body would overlap {}", what(e));
    }
    if shared::worldcol::standing_blocked(spatial, filter, ignore, feet) {
        return "the body would rest on something under its feet and overlap it".into();
    }
    if !shared::worldcol::supported(spatial, filter, ignore, feet) {
        return "the floor does not carry the whole footprint".into();
    }
    "no walkable floor right under it".into()
}

/// What a console `/tp` / Floo / respawn tells its player when it lands somewhere else than asked, or nowhere.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TpOutcome {
    /// Landed at `at` (the asked spot, or the nearest free one).
    Landed { at: Vec3 },
    /// No ground within [`CLEAR_SEARCH_RADIUS_M`] of `asked`; the body went back to `back`.
    NoGround { asked: Vec3, back: Option<Vec3> },
    /// The landing is blocked and no free spot within [`CLEAR_SEARCH_RADIUS_M`]: released there.
    Blocked { at: Vec3 },
}

impl TpOutcome {
    /// The player's notice: always for a failure; for a landing only when `console` (the `/tp` told its player
    /// where it went, before rc187 already at the command).
    pub(crate) fn notice(&self, console: bool) -> Option<String> {
        let p = |v: Vec3| format!("({:.1}, {:.1}, {:.1})", v.x, v.y, v.z);
        match self {
            TpOutcome::Landed { at } => console.then(|| format!("Teleported to {}.", p(*at))),
            TpOutcome::NoGround { asked, back } => Some(format!(
                "Teleport to {} failed: no ground within {CLEAR_SEARCH_RADIUS_M:.0} m.{}",
                p(*asked),
                if back.is_some() { " You were returned to where you started." } else { "" }
            )),
            TpOutcome::Blocked { at } => Some(format!("No free spot within {CLEAR_SEARCH_RADIUS_M:.0} m of {}: you may be stuck. /stuck gets you out.", p(*at))),
        }
    }
}

/// Starts a server-side jump of `e` to `feet` (respawn, curfew escort, console): the body is
/// moved there now and held until the destination is ready on both sides.
pub fn begin(commands: &mut Commands, e: Entity, feet: Vec3, kind: TransitKind, now: f32) {
    commands.entity(e).insert((TpHold { feet, since: now }, TransitKindTag(kind))).remove::<RescuedFrom>();
}

/// rc150: where the fall guard took a body from (feet). The rescue's release never puts it back within
/// [`RESCUE_MIN_M`] of there ([`away_from_rescue`]).
#[derive(Component, Clone, Copy, Debug)]
pub(crate) struct RescuedFrom(pub Vec3);

/// rc150: a rescue landing `to` within [`RESCUE_MIN_M`] of where the body was rescued from (`from`) is the loop
/// itself (Cav_Dungeon_06: rescued at (-0.5, -2.2, -1.3), its fallback's release landed 0.13 m from there, every 2 s):
/// the nearest real footing ([`footing_ok`]) outside that circle instead. `None`: `to` is not that close, or no other
/// footing within [`CLEAR_SEARCH_RADIUS_M`]. `OPENHL_RESCUE_AWAY=0`: never (rc149).
pub(crate) fn away_from_rescue(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, to: Vec3, from: Option<Vec3>) -> Option<Vec3> {
    let from = from.filter(|f| f.distance(to) < RESCUE_MIN_M && shared::social::env_on("OPENHL_RESCUE_AWAY"))?;
    match shared::worldcol::search_clear_feet(
        to,
        CLEAR_SEARCH_RADIUS_M,
        |x, z, y| shared::worldcol::column_floors(spatial, filter, ignore, x, z, y),
        |feet| feet.distance(from) < RESCUE_MIN_M || shared::worldcol::standing_blocked(spatial, filter, ignore, feet),
        |feet| footing_ok(spatial, filter, ignore, feet),
    ) {
        Placement::Moved { feet, .. } => Some(feet),
        _ => None,
    }
}

/// Every fixed tick (before physics): held players stay put.
fn pin_held(mut q: Query<(&TpHold, &mut Position, &mut LinearVelocity)>) {
    for (h, mut pos, mut vel) in &mut q {
        pos.0 = h.feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        vel.0 = Vec3::ZERO;
    }
}

/// After every physics step: held bodies exactly at their pin, at rest. The owner's prediction
/// does the same (`client::transit`), so both states are equal while held — gravity, the float
/// spring and whatever collision each side has loaded under the pin never show up as a rollback.
///
/// The pin comes from the hold components themselves (current as of this tick, like
/// [`pin_held`]'s), not from `Transit`, which `sync_transit` refreshes once per frame: on a Floo
/// arrival frame the fixed ticks would otherwise pull the body back to the fireplace.
fn pin_exact(
    mut q: Query<(Option<&TpHold>, Option<&crate::floo::FlooHold>, Option<&crate::dungeons::DungeonHold>, &mut Position, &mut LinearVelocity, &mut AngularVelocity), With<Transit>>,
) {
    for (tp, floo, dungeon, mut pos, mut vel, mut ang) in &mut q {
        let Some(feet) = tp.map(|h| h.feet).or(floo.map(|h| h.origin)).or(dungeon.map(|h| h.transit().0)) else { continue };
        pos.0 = Transit { pin: feet, ..default() }.pinned_body();
        vel.0 = Vec3::ZERO;
        ang.0 = Vec3::ZERO;
    }
}

/// M07 (gameplay v7): a ready only counts for the jump the server is running now. Before, any
/// `seq` was stored, so a client could answer the *next* jump in advance (`seq + 1`) and be
/// released from its holds without loading. A real client only ever echoes the active `Transit`
/// it was sent, so honest acks are unaffected; a stale or early one is ignored.
fn ack_accepted(t: Option<&Transit>, seq: u32) -> bool {
    t.is_some_and(|t| t.active && t.seq == seq)
}

fn receive_ready(mut commands: Commands, time: Res<Time>, mut links: Query<(&mut MessageReceiver<TransitReady>, &ClientInfo), With<ClientOf>>, mut players: Query<(&Transit, Option<&mut TransitClock>)>) {
    for (mut rx, info) in &mut links {
        // Every ready this frame (a stale one must not hide the current one behind `.last()`).
        let seqs: Vec<u32> = rx.receive().take(8).map(|TransitReady(seq)| seq).collect();
        let Some(p) = info.player else { continue };
        let Ok((t, clock)) = players.get_mut(p) else { continue };
        let Some(seq) = seqs.into_iter().find(|&seq| ack_accepted(Some(t), seq)) else { continue };
        commands.entity(p).insert(ClientAck(seq));
        if let Some(mut clock) = clock
            && clock.ack_at.is_none()
        {
            clock.ack_at = Some(time.elapsed_secs());
        }
    }
}

// `pub(crate)` for the same reason as `ClientAck`/`TransitClock` above: `release_held`'s public
// signature names this type.
pub(crate) type HeldQuery<'a> = (
    Entity,
    Option<&'a PlayerName>,
    &'a TpHold,
    &'a mut Position,
    &'a mut Transform,
    Option<&'a Transit>,
    Option<&'a ClientAck>,
    Has<ServerPlayer>,
    (Option<&'a mut TransitClock>, Option<&'a TransitFrom>),
    Option<&'a CollisionLayers>,
    Option<&'a FallGuard>,
);

/// What never blocks a landing (`release_held`'s capsule clearance): triggers / water volumes and
/// other bodies (players pass through each other; NPCs and creatures step aside).
type NonBlocking = Or<(With<Sensor>, With<shared::movement::Character>)>;

/// `OPENHL_PLACE_CLEAR=0`: A/B only, release on the landing whether or not the capsule fits there.
fn place_clear_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PLACE_CLEAR").map_or(true, |v| v != "0"))
}

/// Walkable floors in the column at `feet` from `top` (the near probe's start) down to
/// [`LANDING_BELOW_M`] under the asked-for height, for [`landing_floor`].
fn landing_floors(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3, top: f32) -> Vec<f32> {
    column_floors_in(spatial, filter, ignore, feet.x, feet.z, top, feet.y - LANDING_BELOW_M)
}

/// The floor a body placed at `feet` stands on when nothing is within the near probe (2 m above,
/// 10 m below): [`landing_floor`] of the walkable floors in its column from [`HIGH_PROBE_M`] above
/// to [`HIGH_PROBE_M`] below (`place_players`: the world.json origin placeholder start, RC31).
pub(crate) fn column_floor(spatial: &SpatialQuery, filter: &SpatialQueryFilter, ignore: &dyn Fn(Entity) -> bool, feet: Vec3) -> Option<f32> {
    let floors = column_floors_in(spatial, filter, ignore, feet.x, feet.z, feet.y + HIGH_PROBE_M, feet.y - HIGH_PROBE_M);
    landing_floor(&floors, feet.y)
}

/// How long a hold at `feet` may wait for its ground: [`GROUND_TIMEOUT_S`], or
/// [`BUILDING_GROUND_TIMEOUT_S`] while the regions under it are still being built / loaded (never
/// "no ground found" just because a cold cache is slower than a warm one).
fn ground_timeout(wc: Option<&WorldCollision>, feet: Vec3) -> f32 {
    if wc.is_some_and(|wc| wc.ground_building(feet)) { BUILDING_GROUND_TIMEOUT_S } else { GROUND_TIMEOUT_S }
}

/// rc156: whether a held body's ground is the Overland's streamed collision: a body in the Overland, or one a respawn /
/// curfew escort takes out of a dungeon (`dungeons::leave_on_respawn` moves it into the Overland's world this frame or
/// the next). A body in a dungeon stands on its instance's colliders (`dungeons::overland_eye`; before rc156 its hold
/// waited for the Overland regions around its dungeon-local feet, which its own focus streamed in for nothing).
pub(crate) fn overland_ground(world: Option<&shared::net::PlayerWorld>, kind: Option<TransitKind>) -> bool {
    crate::dungeons::overland_eye(world) || matches!(kind, Some(TransitKind::Respawn | TransitKind::Curfew))
}

/// rc156: a hold's ground is in: the Overland's around `feet` ([`WorldCollision::ground_ready`]), or a dungeon's
/// instance colliders (built whole; an unknown instance never holds).
pub(crate) fn hold_ground_ready(wc: Option<&WorldCollision>, dungeons: Option<&crate::dungeons::DungeonInstances>, world: Option<&shared::net::PlayerWorld>, overland: bool, feet: Vec3) -> bool {
    if overland {
        return wc.is_none_or(|wc| wc.ground_ready(feet));
    }
    match (world, dungeons) {
        (Some(shared::net::PlayerWorld::Dungeon(k)), Some(d)) => d.ready_colliders(k).unwrap_or(true),
        _ => true,
    }
}

/// Releases held players onto the ground once it is loaded and the owner is ready (or after the
/// timeouts).
/// `OPENHL_RETARGET_KIND_FIX=0`: an arrival retarget takes the kind of whatever `Transit` the player
/// last had, even one for a previous jump (RC59). See [`release_held`].
fn retarget_kind_fix() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_RETARGET_KIND_FIX").is_ok_and(|v| v.trim() == "0"))
}

pub(crate) fn release_held(
    mut commands: Commands,
    time: Res<Time>,
    cfg: Res<TransitConfig>,
    wc: Option<Res<WorldCollision>>,
    mut set: ParamSet<(SpatialQuery, Query<HeldQuery>, Query<(Entity, &Position, Option<&TpHold>, &ServerPlayer)>)>,
    non_blocking: Query<(), NonBlocking>,
    kinds: Query<&TransitKindTag>,
    retargeted: Query<&ArrivalRetargeted>,
    stairs: Option<Res<crate::ambient::Staircases>>,
    stair_defs: Option<Res<shared::stairs::StairDefs>>,
    settings: Option<Res<crate::ServerSettings>>,
    rescued: Query<&RescuedFrom>,
    (worlds, dungeons): (Query<&shared::net::PlayerWorld>, Option<Res<crate::dungeons::DungeonInstances>>),
    // rc187: the player's notice when a jump lands elsewhere or nowhere, and what blocked a landing (the log).
    (mut notices, colliders): (Query<&mut lightyear::prelude::MessageSender<shared::net::ServerNotice>>, Query<&shared::worldcol::WorldCollider>),
) {
    let now = time.elapsed_secs();
    let mut todo: Vec<(Entity, Vec3, f32, bool)> = vec![];
    // Where every player stands or is held to land (a held body's pin is where it will stand), and its link.
    let (mut taken, links): (Taken, std::collections::HashMap<Entity, Entity>) = {
        let q = set.p2();
        (Taken(q.iter().map(|(p, pos, h, _)| (p, h.map_or(pos.0 - Vec3::Y * FLOAT_HEIGHT, |h| h.feet))).collect()), q.iter().map(|(p, _, _, sp)| (p, sp.link)).collect())
    };
    let what = |x: Entity| match colliders.get(x).ok().and_then(|c| settings.as_ref().and_then(|s| s.world.as_ref()).and_then(|w| w.regions.get(c.0))) {
        Some(r) => format!("world geometry of {}", r.key),
        None => format!("{x:?}"),
    };
    for (e, _, h, _, _, _, _, _, (clock, _), _, _) in set.p1().iter_mut() {
        let waited = now - h.since;
        // rc156: a hold in a dungeon waits for its instance's colliders, never for the Overland's (`overland_ground`).
        let world = worlds.get(e).ok();
        let overland = overland_ground(world, kinds.get(e).ok().map(|k| k.0));
        let owc = wc.as_deref().filter(|_| overland);
        // rc93: a pin on a flying stair that is not standing ground yet (the held body at the pin
        // builds it, `ambient::drive_staircases`): wait for it instead of landing on whatever is
        // under or over the apart flight.
        if waited < STAIR_HOLD_WAIT_S
            && overland
            && let (Some(st), Some(defs)) = (&stairs, &stair_defs)
            && st.pending_at(defs, settings.as_ref().and_then(|s| s.world.as_deref()), h.feet + Vec3::Y * FLOAT_HEIGHT)
        {
            continue;
        }
        if hold_ground_ready(owc, dungeons.as_deref(), world, overland, h.feet) {
            if let Some(mut c) = clock
                && c.ground_at.is_none()
            {
                c.ground_at = Some(now);
            }
            todo.push((e, h.feet, waited, overland));
        } else if waited >= ground_timeout(owc, h.feet) {
            todo.push((e, h.feet, waited, overland));
        } else if let Some(wc) = owc
            && let Some(mut c) = clock
            && now - c.pending_logged > 5.0
            && waited > 5.0
        {
            c.pending_logged = now;
            info!("transit: still waiting for collision under ({:.1}, {:.1}, {:.1}): {}", h.feet.x, h.feet.y, h.feet.z, wc.ground_pending(h.feet).join(", "));
        }
    }
    for (e, feet, waited, overland) in todo {
        let timeout = ground_timeout(wc.as_deref().filter(|_| overland), feet);
        let mut probe = feet + Vec3::Y * 2.0;
        // The body's own collision layers (a dungeon's local frame shares coordinates with the
        // castle: only its own layer is its floor).
        let mut filter = SpatialQueryFilter::from_excluded_entities([e]);
        if let Ok(Some(l)) = set.p1().get(e).map(|h| h.9.copied()) {
            // Never onto an invisible blocker (and never another world's: blockers filter by world).
            filter = filter.with_mask(crate::dungeons::query_mask(&l));
        }
        let mut hit = set.p0().cast_ray(probe, Dir3::NEG_Y, 12.0, true, &filter).map(|h| h.distance);
        let ignore = |x: Entity| x == e || non_blocking.contains(x);
        if hit.is_some_and(|d| d <= 1e-4) && place_clear_enabled() {
            // The probe 2 m over the target started inside a solid (the Great Hall's blockers over
            // its tables reach 3.4 m up): a 0 m hit, which released the body at the probe's own
            // height, inside it. Take the walkable floor at / under the asked-for height in that
            // column instead (through the solid; `landing_floor`), else the target itself; the
            // capsule clearance below then moves the body out of whatever it still overlaps.
            let floors = landing_floors(&set.p0(), &filter, &ignore, feet, probe.y);
            hit = Some(probe.y - landing_floor(&floors, feet.y).unwrap_or(feet.y));
        } else if let Some(d) = hit
            && probe.y - d > feet.y + LANDING_STEP_M
            && place_clear_enabled()
        {
            // render-128: the first surface under the probe is well over the asked-for feet: the
            // top of the Great Hall's invisible table blocker (3.4 m up; a `/tp` 2.45 m over the
            // floor released the body standing on it in mid-air), roots and beams over a dungeon's
            // floor (Herbology_Forgotten_Dungeon). A walkable floor at / under the asked height in the column
            // wins; the surface above stays only when there is none (a target under the ground).
            let floors = landing_floors(&set.p0(), &filter, &ignore, feet, probe.y);
            if let Some(y) = landing_floor(&floors, feet.y).filter(|&y| y <= feet.y + LANDING_STEP_M) {
                hit = Some(probe.y - y);
            }
        }
        // Collision dungeon-1: a fall rescue goes back to a footing checked when it was recorded
        // and again when the rescue began. Should it still have no floor under it (the collision
        // changed meanwhile), the nearest real footing around it; never the far probes below: their
        // "first surface over the point" is the hillside 28 m over a cave mouth (the Cairn vault
        // hallway rescue landed the owner inside the mountain).
        let rescue = kinds.get(e).is_ok_and(|k| k.0 == TransitKind::Rescue);
        let occupied = |p: Vec3| taken.by_other(e, p);
        // The pin as held this frame (the arrival retarget compares the landing with it).
        let pin = feet;
        let mut feet = feet;
        let mut moved = false;
        if rescue
            && hit.is_none()
            && place_clear_enabled()
            && let Placement::Moved { feet: to, dist, .. } = nearest_footing(&set.p0(), &filter, &ignore, feet, &occupied)
        {
            info!("transit: rescue pin ({:.2}, {:.2}, {:.2}) has no floor now; nearest footing {dist:.2} m away at ({:.2}, {:.2}, {:.2})", feet.x, feet.y, feet.z, to.x, to.y, to.z);
            feet = to;
            probe = to;
            hit = Some(0.0);
            moved = true;
        }
        if hit.is_none() && !rescue {
            // A target under the surface (render-39/40 L: `/tp` 5 m below East Main Street, so
            // the downward ray started under the one-sided ground and found nothing, and the
            // release dropped the player into the void). Land on the first surface above it
            // instead, never a free fall. Only reached when the near probe misses.
            let high = feet + Vec3::Y * HIGH_PROBE_M;
            if let Some(d) = set.p0().cast_ray(high, Dir3::NEG_Y, HIGH_PROBE_M + 12.0, true, &filter).map(|h| h.distance) {
                probe = high;
                hit = Some(d);
            }
        }
        // Trailer shoot (2026-12-01): no surface anywhere in the target's column, though the ground around it is in
        // (a seam in Hogsmeade's street collision at (28.7, -50.4, -560.3); points 1.3 m away land): the nearest
        // standable spot around it at about the asked height, before the far probes below (which found nothing
        // there either, so the hold ran out and returned the player to the start without a word).
        if hit.is_none()
            && !rescue
            && waited >= FAR_BELOW_WAIT_S
            && place_clear_enabled()
            && let Placement::Moved { feet: to, dist, .. } = nearest_footing(&set.p0(), &filter, &ignore, feet, &occupied)
        {
            info!("transit: no floor in the column at ({:.2}, {:.2}, {:.2}); nearest standable spot {dist:.2} m away at ({:.2}, {:.2}, {:.2})", feet.x, feet.y, feet.z, to.x, to.y, to.z);
            feet = to;
            probe = to;
            hit = Some(0.0);
            moved = true;
        }
        if hit.is_none() && waited >= FAR_BELOW_WAIT_S {
            // stab-1: a wrong-height target (polish-9 meadow / plaza, render-42 L): the nearest
            // floor further below, or above (the first surface over the point, then the top of
            // it), whichever is closer; never a release into the void.
            let below = set.p0().cast_ray(feet, Dir3::NEG_Y, DEEP_PROBE_M, true, &filter).map(|h| feet.y - h.distance);
            let above = set.p0().cast_ray(feet, Dir3::Y, UP_PROBE_M, true, &filter).filter(|_| !rescue).and_then(|h| {
                let top = feet + Vec3::Y * (h.distance + 3.0);
                set.p0().cast_ray(top, Dir3::NEG_Y, 3.5, true, &filter).map(|t| top.y - t.distance)
            });
            let y = match (below, above) {
                (Some(b), Some(a)) => Some(if feet.y - b <= a - feet.y { b } else { a }),
                (b, a) => b.or(a),
            };
            if let Some(y) = y {
                probe = Vec3::new(feet.x, y, feet.z);
                hit = Some(0.0);
            }
        }
        if hit.is_none() && waited < timeout {
            continue;
        }
        // Ground far below the asked-for height: the floor there (an interior's, a storey's) may
        // not be loaded yet — a Great Hall teleport landed on the cellar 7 m down. Wait for it
        // a while before taking what is there (docs/design/npc-schedules.md, verification).
        if hit.is_some_and(|d| probe.y - d < feet.y - 2.0) && waited < FAR_BELOW_WAIT_S {
            continue;
        }
        // Arrival pass (2026-10-31): the landing is known now. A player whose landing is not the
        // pin (a debug `/tp` into the Grand Staircase's air: the floor 24 m below in
        // `hwi_slytherin_int`, which the windowed client streams only once the body is inside it)
        // is first held *at the landing* as a new jump (`sync_transit` bumps the seq), so the
        // owner's curtain prefetches and gates on the ground the body will really stand on and
        // both sides release from the same pin: no ~8 s of predicted falling, no release snap.
        if cfg.enabled
            && arrival_retarget_enabled()
            && let Some(d) = hit
        {
            let Ok((from_seq, kind, is_player, since)) = set.p1().get(e).map(|h| (h.5.map_or(0, |t| t.seq), h.5.map(|t| t.kind), h.7, h.2.since)) else { continue };
            // RC60 gate: a hold put in place this tick without a kind tag (`/tpnpc`) is retargeted
            // before `sync_transit` has published its own `Transit`: the replicated one still
            // describes the previous jump (a Room of Requirement exit: Dungeon), so the new jump
            // went out as a Dungeon jump, the client started a world swap into the world it was
            // already in, and every later jump waited for "world" forever (the curfew escort after
            // a catch hung the client). Only a `Transit` for this pin lends its kind; otherwise the
            // jump is a Teleport. `OPENHL_RETARGET_KIND_FIX=0`: the previous jump's kind (RC59).
            let kind = if retarget_kind_fix() {
                let ours = set.p1().get(e).ok().and_then(|h| h.5).is_some_and(|t| t.active && t.dest.distance(pin) <= 1.0);
                if ours { kind } else { Some(TransitKind::Teleport) }
            } else {
                kind
            };
            let done = retargeted.get(e).is_ok_and(|r| r.feet.distance(pin) < 1e-3);
            if is_player && !done {
                let landing = Vec3::new(feet.x, probe.y - d, feet.z);
                let to = if place_clear_enabled() {
                    let placed = match clear_spot(&set.p0(), &filter, &ignore, landing, &occupied) {
                        m @ Placement::Moved { .. } => m,
                        Placement::Clear if footing_check_enabled() => nearest_footing(&set.p0(), &filter, &ignore, landing, &occupied),
                        other => other,
                    };
                    match placed {
                        Placement::Moved { feet: to, dist, .. } => {
                            let why = unstandable_why(&set.p0(), &filter, &ignore, landing, occupied(landing), &what);
                            info!("transit #{from_seq}: landing ({:.2}, {:.2}, {:.2}) is not standable ({why}); nearest free spot {dist:.2} m away", landing.x, landing.y, landing.z);
                            to
                        }
                        _ => landing,
                    }
                } else {
                    landing
                };
                // rc150: a rescue's landing never back where the body was rescued from.
                let from = rescued.get(e).ok().map(|r| r.0);
                let to = match away_from_rescue(&set.p0(), &filter, &ignore, to, from) {
                    Some(a) => {
                        info!("transit #{from_seq}: rescue landing ({:.2}, {:.2}, {:.2}) is where the body was rescued from; nearest other footing ({:.2}, {:.2}, {:.2})", to.x, to.y, to.z, a.x, a.y, a.z);
                        a
                    }
                    None => {
                        if from.is_some_and(|f| f.distance(to) < RESCUE_MIN_M) {
                            warn!("transit #{from_seq}: rescue landing ({:.2}, {:.2}, {:.2}) is where the body was rescued from, and no other footing within {CLEAR_SEARCH_RADIUS_M} m", to.x, to.y, to.z);
                        }
                        to
                    }
                };
                // From the pin as held (a rescue / column-search move above already changed `feet`).
                let d = to.distance(pin);
                if d > ARRIVAL_RETARGET_M.get() {
                    let mut ec = commands.entity(e);
                    ec.insert((TpHold { feet: to, since }, ArrivalRetargeted { feet: to, from_seq: Some(from_seq) }));
                    if !kinds.contains(e)
                        && let Some(k) = kind
                    {
                        ec.insert(TransitKindTag(k));
                    }
                    info!(
                        "transit #{from_seq}: arrival retarget: landing ({:.2}, {:.2}, {:.2}) is {d:.2} m from the pin ({:.2}, {:.2}, {:.2}); held there as a new jump so the owner loads and gates on it (OPENHL_ARRIVAL_RETARGET=0: release from the pin)",
                        to.x, to.y, to.z, pin.x, pin.y, pin.z
                    );
                    taken.claim(e, to);
                    continue;
                }
                commands.entity(e).insert(ArrivalRetargeted { feet: pin, from_seq: None });
            }
        }
        // The owner's own copy of the destination (players only; NPC travellers have no client).
        // A player's hold always shows as an active `Transit` first (`sync_transit` runs after
        // this), so even a short `/tp` waits for the client to cover and answer.
        let acked = {
            let q = set.p1();
            let Ok((.., transit, ack, is_player, _, _, _)) = q.get(e) else { continue };
            !cfg.enabled || !is_player || transit.is_some_and(|t| t.active && ack.is_some_and(|a| a.0 == t.seq))
        };
        if !acked && waited < ACK_TIMEOUT_S {
            // Transit hardening: a hold that is ready on this side and waits only for its client
            // says so (a client stuck behind its curtain answers nothing; the hold still ends at
            // ACK_TIMEOUT_S, and a server jump begun meanwhile supersedes it, `sync_transit`).
            if waited >= ACK_STUCK_LOG_S {
                let mut q = set.p1();
                if let Ok((_, name, _, _, _, transit, _, _, (Some(mut c), _), _, _)) = q.get_mut(e)
                    && now - c.ack_logged >= ACK_STUCK_LOG_S
                {
                    c.ack_logged = now;
                    warn!(
                        "transit #{}: {} held {waited:.0} s at ({:.1}, {:.1}, {:.1}) with the ground ready, waiting only for the client's answer (released at {ACK_TIMEOUT_S:.0} s regardless)",
                        transit.map_or(0, |t| t.seq),
                        name.map_or("<npc>", |n| n.0.as_str()),
                        feet.x,
                        feet.y,
                        feet.z
                    );
                }
            }
            continue;
        }
        // Capsule clearance: a landing in furniture / a wall / under a low beam (a `/tp` onto a
        // Great Hall table, a fireplace's mantel, a respawn spot a prop now stands on) moves to the
        // nearest free pose on walkable ground (`worldcol::clear_feet`) instead of releasing the
        // body inside it (stuck, or shot out by the solver's depenetration).
        let placement = hit.filter(|_| place_clear_enabled()).map(|d| {
            let landing = Vec3::new(feet.x, probe.y - d, feet.z);
            let mut p = clear_spot(&set.p0(), &filter, &ignore, landing, &occupied);
            // Collision dungeon-1: a clear landing on a lip or a ledge (the census's dungeon
            // arrivals with ground under half their footprint) moves onto the nearest real
            // footing; none near: as before.
            if p == Placement::Clear
                && footing_check_enabled()
                && let m @ Placement::Moved { .. } = nearest_footing(&set.p0(), &filter, &ignore, landing, &occupied)
            {
                p = m;
            }
            let why = matches!(p, Placement::Moved { .. }).then(|| unstandable_why(&set.p0(), &filter, &ignore, landing, occupied(landing), &what));
            (landing, p, why)
        });
        let mut q = set.p1();
        let Ok((_, name, _, mut pos, mut tf, _, _, _, (clock, from), _, guard)) = q.get_mut(e) else { continue };
        let who = name.map_or("<npc>", |n| n.0.as_str());
        if moved {
            pos.0.x = feet.x;
            pos.0.z = feet.z;
        }
        let mut blocked_at = None;
        match placement {
            Some((landing, Placement::Moved { feet: to, dist, tried }, why)) => {
                info!(
                    "transit: placement: {who}'s landing ({:.2}, {:.2}, {:.2}) is not standable ({}); nearest clear pose {dist:.2} m away at ({:.2}, {:.2}, {:.2}) ({tried} poses tried)",
                    landing.x,
                    landing.y,
                    landing.z,
                    why.unwrap_or_default(),
                    to.x,
                    to.y,
                    to.z
                );
                pos.0.x = to.x;
                pos.0.z = to.z;
                probe = to;
                hit = Some(0.0);
            }
            Some((landing, Placement::NoneFound { tried }, _)) => {
                warn!(
                    "transit: placement: {who}'s landing ({:.2}, {:.2}, {:.2}) is blocked and no clear pose within {CLEAR_SEARCH_RADIUS_M} m ({tried} tried); releasing there",
                    landing.x, landing.y, landing.z
                );
                blocked_at = Some(landing);
            }
            _ => {}
        }
        // No ground anywhere at the target: back to where the teleport started, else to the
        // player's last safe footing (a respawn / escort / Floo target with no floor), never
        // into the void.
        let back = from.map(|f| f.0).or(guard.and_then(|g| g.safe));
        let returned = hit.is_none() && back.is_some();
        if let Some(d) = hit {
            pos.0.y = probe.y - d + FLOAT_HEIGHT + 0.05;
            tf.translation = pos.0;
        } else if let Some(back) = back {
            pos.0 = back + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            tf.translation = pos.0;
        }
        let landed = pos.0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        taken.claim(e, landed);
        // rc187: the player hears what happened: a console `/tp` where it landed, any failure why (it used to come
        // back to its start after 20 s without a word, and the console said "teleported" at the command).
        let console = from.is_some() && kinds.get(e).is_ok_and(|k| k.0 == TransitKind::Teleport);
        let outcome = match (hit, blocked_at) {
            (None, _) => TpOutcome::NoGround { asked: feet, back },
            (Some(_), Some(at)) => TpOutcome::Blocked { at },
            (Some(_), None) => TpOutcome::Landed { at: landed },
        };
        if console {
            match &outcome {
                TpOutcome::Landed { at } => println!("/tp: {who} landed at ({:.1}, {:.1}, {:.1})", at.x, at.y, at.z),
                TpOutcome::NoGround { asked, .. } => println!("/tp: {who} not placed: no ground within {CLEAR_SEARCH_RADIUS_M:.0} m of ({:.1}, {:.1}, {:.1}); returned to ({:.1}, {:.1}, {:.1})", asked.x, asked.y, asked.z, landed.x, landed.y, landed.z),
                TpOutcome::Blocked { at } => println!("/tp: {who} placed at ({:.1}, {:.1}, {:.1}), which is blocked: no free spot within {CLEAR_SEARCH_RADIUS_M:.0} m", at.x, at.y, at.z),
            }
        }
        if let Some(text) = outcome.notice(console)
            && let Some(mut tx) = links.get(&e).and_then(|l| notices.get_mut(*l).ok())
        {
            tx.send::<shared::net::ReliableChannel>(shared::net::ServerNotice { text, kicked: false });
        }
        commands.entity(e).remove::<(TpHold, TransitKindTag, TransitFrom, ArrivalRetargeted, RescueEscalated, RescuedFrom)>();
        let timeline = clock.map_or(String::new(), |c| {
            let f = |t: Option<f32>| t.map_or("-".to_owned(), |t| format!("{:.1} s", t - c.started));
            format!(" | since start {:.1} s: ground {}, client ready {}", now - c.started, f(c.ground_at), f(c.ack_at))
        });
        let line = format!(
            "{who} released at ({:.2}, {:.2}, {:.2}) after {waited:.1} s{}{}{timeline}",
            pos.x,
            pos.y - FLOAT_HEIGHT,
            pos.z,
            if returned { " (no ground found: returned to the teleport's start / last safe footing)" } else if hit.is_none() { " (no ground found)" } else { "" },
            if acked { "" } else { " (client never answered)" }
        );
        if acked { info!("{line}") } else { warn!("{line}") }
    }
}

type SyncQuery<'a> = (
    Entity,
    Option<&'a TpHold>,
    Option<&'a crate::floo::FlooHold>,
    Option<&'a crate::dungeons::DungeonHold>,
    Option<&'a TransitKindTag>,
    Option<&'a mut Transit>,
    Option<&'a DestFocus>,
    Option<&'a ArrivalRetargeted>,
    (Option<&'a shared::net::PlayerWorld>, Option<&'a ClientAck>, Option<&'a TransitClock>),
);

/// `OPENHL_TRANSIT_KIND_CHECK=0`: send whatever kind a new jump was given (RC60: a Dungeon kind
/// on a plain hold inside one world reached the client, which began a world swap that never ended).
fn kind_check_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TRANSIT_KIND_CHECK").is_ok_and(|v| v.trim() == "0"))
}

/// RC61 follow-ups (`OPENHL_TRANSIT_SUPERSEDE_STRICT`, default on): a superseded jump is a WARN only
/// when it was genuinely stuck, waiting only for its client for [`ACK_STUCK_LOG_S`] or longer (the
/// same bar as the "waiting only for the client's answer" line). `=0`: every unanswered one warns
/// (RC61: a normal dungeon arrival retarget logged a WARN).
fn supersede_strict() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TRANSIT_SUPERSEDE_STRICT").is_ok_and(|v| v.trim() == "0"))
}

/// Is a superseded jump worth a warning? `client_wait`: seconds it had waited only for its client.
fn superseded_stuck(answered: bool, client_wait: Option<f32>, strict: bool) -> bool {
    !answered && (!strict || client_wait.is_some_and(|w| w >= ACK_STUCK_LOG_S))
}

/// Overrides `OPENHL_TRANSIT_KIND_CHECK` (tests run both ways in one process).
#[derive(Resource, Clone, Copy)]
pub struct KindCheck(pub bool);

/// Transit hardening (RC60 follow-up): the kind a new jump may be sent with. A `Dungeon` jump is a
/// move between worlds and only a [`crate::dungeons::DungeonHold`] makes one; a `Floo` jump plays
/// the flame and only a [`crate::floo::FlooHold`] makes one. Either may also continue the active
/// jump of the same kind (its tail, or its arrival retarget, behind the same curtain). Anything else
/// (a plain hold that inherited a stale kind) is sent as a `Teleport`: the client treats a `Dungeon`
/// jump as a world swap, and a swap into the world it is already in never finished.
fn checked_kind(kind: TransitKind, floo: bool, dungeon: bool, prev: &Transit) -> TransitKind {
    let continues = prev.active && prev.kind == kind;
    match kind {
        TransitKind::Dungeon if !dungeon && !continues => TransitKind::Teleport,
        TransitKind::Floo if !floo && !continues => TransitKind::Teleport,
        k => k,
    }
}
type Travellers = Or<(With<TpHold>, With<crate::floo::FlooHold>, With<crate::dungeons::DungeonHold>, With<Transit>)>;

/// Transit tunables (`transit.*`; docs/properties/transit.md).
pub mod tuning {
    shared::tunables! {
        prefix = "transit";
        /// M03: after a teleport's release, the release keeps being re-sent for this long, so a client
        /// that lost the one update under lag or loss still sees it (otherwise it stays behind its
        /// loading curtain while the server moves the body: a rollback storm).
        #[prop(unit = "s", min = 0.0, max = 30.0)]
        pub static RELEASE_ECHO_S: f32 = 2.0;
        /// Arrival pass: a player's landing further than this from its hold's pin is held at the
        /// landing as a new jump before the release (`OPENHL_ARRIVAL_RETARGET=0`: never).
        #[prop(unit = "m", min = 0.01, max = 10.0)]
        pub static ARRIVAL_RETARGET_M: f32 = 0.1;
        /// rc89 fall-through recovery: the kill plane under a point is the lowest region over it
        /// minus this much (m); a body below it is out of the world and goes back to its last safe
        /// footing (was one plane for the whole world: the world's lowest region minus 100 m).
        #[prop(unit = "m", min = 5.0, max = 2000.0)]
        pub static KILL_PLANE_MARGIN_M: f32 = 100.0;
        /// rc89: falling on foot this long (s) without landing is never a real fall (the castle's
        /// tallest drop is ~6 s): back to the last safe footing.
        #[prop(unit = "s", min = 3.0, max = 120.0)]
        pub static FALL_RESCUE_S: f32 = 15.0;
        /// rc89: a body on foot whose standing capsule stays inside world geometry this long (s) is
        /// in a wall or under a floor: back to the last safe footing. 0 = never.
        #[prop(unit = "s", min = 0.0, max = 60.0)]
        pub static INSIDE_SOLID_S: f32 = 2.0;
        /// rc93: a body on foot that has been falling (no ground under it) this long (s) while its
        /// feet stayed within 0.5 m is held in the air by geometry: back to the last safe footing.
        /// 0 = never (only [`FALL_RESCUE_S`] then ends it).
        #[prop(unit = "s", min = 0.0, max = 5.0)]
        pub static HELD_RESCUE_S: f32 = 4.0;
        /// rc89: a rescue whose ground is still not in after this long (s), or a body rescued
        /// [`RESCUE_LOOP_N`] times within a minute, goes to the nearest Floo flame whose ground is
        /// in, else the spawn (kept loaded from boot), instead of waiting on (the owner's live
        /// rescue on 2026-11-16 held 170 s, released into the void and was rescued again).
        #[prop(unit = "s", min = 5.0, max = 170.0)]
        pub static RESCUE_GROUND_WAIT_S: f32 = 20.0;
        /// rc89: rescues within 60 s that count as a loop (see [`RESCUE_GROUND_WAIT_S`]).
        #[prop(min = 2.0, max = 20.0)]
        pub static RESCUE_LOOP_N: u32 = 3;
        /// rc89 `/stuck`: a player may ask once per this long (s).
        #[prop(unit = "s", min = 0.0, max = 3600.0)]
        pub static STUCK_COOLDOWN_S: f32 = 120.0;
        /// rc89 `/stuck` is refused this long (s) after the player last took damage (no escaping
        /// a fight).
        #[prop(unit = "s", min = 0.0, max = 120.0)]
        pub static STUCK_COMBAT_S: f32 = 10.0;
        /// rc96 `/stuck` again within this long (s) of the last one, still within
        /// [`STUCK_ANCHOR_NEAR_M`] of where it put the player, goes to a safe anchor (their house's
        /// common room, else the nearest always-loaded anchor / the spawn). 0 = never.
        #[prop(unit = "s", min = 0.0, max = 600.0)]
        pub static STUCK_ANCHOR_WINDOW_S: f32 = 60.0;
        /// rc96: within this distance (m) of where the last `/stuck` put them, a player is still
        /// stuck (see [`STUCK_ANCHOR_WINDOW_S`]).
        #[prop(unit = "m", min = 0.5, max = 20.0)]
        pub static STUCK_ANCHOR_NEAR_M: f32 = 4.0;
        /// rc96: a `/stuck` to a safe anchor at most once per this long (s); refused while cursed
        /// or in a duel as well as in a fight.
        #[prop(unit = "s", min = 0.0, max = 3600.0)]
        pub static STUCK_ANCHOR_COOLDOWN_S: f32 = 300.0;
        /// rc96: a `/stuck` footing whose walkable floor ends within this distance (m) is a dead-end
        /// pocket (`nav::Fill`): that `/stuck` goes to a safe anchor at once. 0 = no check.
        #[prop(unit = "m", min = 0.0, max = 30.0)]
        pub static STUCK_POCKET_M: f32 = 8.0;
    }
}
use tuning::{
    ARRIVAL_RETARGET_M, FALL_RESCUE_S, HELD_RESCUE_S, INSIDE_SOLID_S, KILL_PLANE_MARGIN_M, RELEASE_ECHO_S, RESCUE_GROUND_WAIT_S, RESCUE_LOOP_N, STUCK_ANCHOR_COOLDOWN_S, STUCK_ANCHOR_NEAR_M,
    STUCK_ANCHOR_WINDOW_S, STUCK_COMBAT_S, STUCK_COOLDOWN_S, STUCK_POCKET_M,
};

/// Mirrors every player's hold into its replicated [`Transit`] and keeps the departure focus.

/// M03 (WAN acceptance, 2026-10-06): after a release, `Transit` is marked changed every frame for
/// [`RELEASE_ECHO_S`], so the owner gets it in fresh replication mutations. Under lag + loss a
/// client sometimes never saw the one mutation that carried the release (seen ~once per lagged
/// duel run, after a KO respawn or `/tp`): it stayed behind its curtain with its prediction pinned
/// while the server moved the body, a 15-20 s storm of ~130 rollbacks per 5 s until the next jump.
#[derive(Component)]
struct ReleaseEcho {
    until: f32,
}

/// M03 (gameplay v5): the start of a jump is echoed the same way, for as long as it is active.
/// y250 run: `/tp` #8's start never reached Ben (his log has #7 then #9), so he never sent
/// `TransitReady` and the server pinned his body for 15 s while his client walked on, ~95
/// rollbacks per 5 s until the next `/tp`. (~40 B per send while held; holds last ~0.4 s.)
fn echo_active(mut q: Query<&mut Transit>) {
    for mut t in &mut q {
        if t.active {
            t.set_changed();
        }
    }
}

fn echo_release(mut commands: Commands, time: Res<Time>, mut q: Query<(Entity, &ReleaseEcho, &mut Transit)>) {
    let now = time.elapsed_secs();
    for (e, echo, mut t) in &mut q {
        if t.active || now >= echo.until {
            commands.entity(e).try_remove::<ReleaseEcho>();
        } else {
            t.set_changed();
        }
    }
}

fn sync_transit(
    mut commands: Commands,
    time: Res<Time>,
    cfg: Res<TransitConfig>,
    kind_check: Option<Res<KindCheck>>,
    mut q: Query<SyncQuery, Travellers>,
    mut foci: Query<&mut Transform, With<CollisionFocus>>,
) {
    let now = time.elapsed_secs();
    let kind_check = kind_check.map_or_else(kind_check_enabled, |k| k.0);
    for (e, tp, floo, dungeon, tag, transit, focus, retarget, (world, ack, clock)) in &mut q {
        // (kind, pin, dest, arrived, the destination streams in this server's Overland)
        let state = if let Some(h) = floo {
            Some((TransitKind::Floo, h.origin, h.target, false, true))
        } else if let Some(h) = dungeon {
            let (origin, dest, overland) = h.transit();
            Some((TransitKind::Dungeon, origin, dest, false, overland))
        } else {
            tp.map(|h| (tag.map_or(TransitKind::Teleport, |t| t.0), h.feet, h.feet, true, true))
        };
        let prev = transit.as_deref().copied().unwrap_or_default();
        let next = match state {
            Some((kind, pin, dest, arrived, _)) => {
                // A new jump: nothing active, or a different destination (a second /tp). The
                // tail of a Floo / dungeon jump (same destination) keeps its seq and kind.
                // (An arrival retarget is always a new jump: the owner answers for the landing.)
                let retargeted = retarget.is_some_and(|r| r.from_seq == Some(prev.seq) && r.feet.distance(dest) < 1e-3);
                let fresh = !prev.active || prev.dest.distance(dest) > 1.0 || retargeted;
                let mut kind = if fresh || tag.is_some() { kind } else { prev.kind };
                if fresh && kind_check {
                    let checked = checked_kind(kind, floo.is_some(), dungeon.is_some(), &prev);
                    if checked != kind {
                        warn!(
                            "transit #{}: a {kind:?} jump of {e:?} to ({:.1}, {:.1}, {:.1}) with no {} behind it (world {:?} before and after); sent as a {checked:?} (OPENHL_TRANSIT_KIND_CHECK=0: as given)",
                            prev.seq.wrapping_add(1),
                            dest.x,
                            dest.y,
                            dest.z,
                            if kind == TransitKind::Floo { "Floo departure" } else { "world change" },
                            world
                        );
                        kind = checked;
                    }
                }
                Transit { seq: if fresh { prev.seq.wrapping_add(1) } else { prev.seq }, active: true, kind, pin, dest, arrived }
            }
            None => Transit { active: false, ..prev },
        };
        if next != prev || transit.is_none() {
            if next.active && (!prev.active || next.seq != prev.seq) {
                // A jump still pending when a new one starts (an escort or a respawn over a `/tp`
                // the client never answered) is superseded, never queued behind: say so.
                if prev.active && next.seq != prev.seq && !retarget.is_some_and(|r| r.from_seq == Some(prev.seq)) {
                    let answered = ack.is_some_and(|a| a.0 == prev.seq);
                    let age = clock.map_or(String::new(), |c| format!(" after {:.1} s", now - c.started));
                    // RC61 follow-ups: how long the jump had waited only for its client (its ground
                    // ready on this side). A dungeon arrival (the hold replaced at the landing) or a
                    // quick second `/tp` was never waiting on the client: not a warning.
                    let client_wait = clock.and_then(|c| c.ground_at).map(|g| now - g);
                    let stuck = superseded_stuck(answered, client_wait, supersede_strict());
                    let msg = format!(
                        "transit #{}: {:?} of {e:?} superseded by #{} ({:?}){age}{}",
                        prev.seq,
                        prev.kind,
                        next.seq,
                        next.kind,
                        match (answered, client_wait) {
                            (true, _) => String::new(),
                            (false, Some(w)) => format!(" (its client had not answered, {w:.1} s after the ground was ready)"),
                            (false, None) => " (before its client could answer)".to_owned(),
                        }
                    );
                    if stuck { warn!("{msg}") } else { info!("{msg}") }
                }
                info!("transit #{}: {:?} of {e:?} to ({:.1}, {:.1}, {:.1})", next.seq, next.kind, next.dest.x, next.dest.y, next.dest.z);
                commands.entity(e).insert(TransitClock { started: now, ..default() });
            }
            // M03: the release is re-sent for a while (see `echo_release`).
            if prev.active && !next.active {
                commands.entity(e).insert(ReleaseEcho { until: now + RELEASE_ECHO_S.get() });
            }
            match transit {
                Some(mut t) => *t = next,
                None if next.active => {
                    commands.entity(e).insert(next);
                }
                None => {}
            }
        }
        // Departure focus (players and NPC travellers alike).
        let want_focus = cfg.enabled && next.active && !next.arrived && state.is_some_and(|s| s.4);
        match (want_focus, focus) {
            (true, Some(f)) => {
                if let Ok(mut tf) = foci.get_mut(f.0) {
                    tf.translation = next.dest;
                }
            }
            (true, None) => {
                let f = commands.spawn((Name::new("TransitDestFocus"), CollisionFocus, shared::worldcol::UrgentFocus, Transform::from_translation(next.dest), GlobalTransform::from_translation(next.dest))).id();
                commands.entity(e).insert(DestFocus(f));
            }
            (false, Some(f)) => {
                commands.entity(f.0).try_despawn();
                commands.entity(e).remove::<DestFocus>();
            }
            (false, None) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// `OPENHL_TRANSIT_DIAG=1`: where a server frame goes (the arrival hitch hunt)
// ---------------------------------------------------------------------------

/// Worst values over a 5 s window: whole frames, the fixed ticks inside them, and avian's own
/// timers for the worst tick (collider-tree optimise / update, broad / narrow phase).
#[derive(Resource, Default)]
struct CostDiag {
    frame_start: Option<std::time::Instant>,
    tick_start: Option<std::time::Instant>,
    frame_fixed_ms: f32,
    frame_ticks: u32,
    window_start: Option<std::time::Instant>,
    frames: u32,
    frame_max: f32,
    frame_max_fixed: f32,
    frame_max_ticks: u32,
    tick_max: f32,
    tick_max_parts: [f32; 4],
    /// Marks inside this frame (PreUpdate, Update, PostUpdate) and the worst frame's split.
    marks: [Option<std::time::Instant>; 3],
    frame_max_split: [f32; 3],
}

fn diag_mark<const I: usize>(mut d: ResMut<CostDiag>) {
    d.marks[I] = Some(std::time::Instant::now());
}

fn diag_frame_start(mut d: ResMut<CostDiag>) {
    d.frame_start = Some(std::time::Instant::now());
    d.frame_fixed_ms = 0.0;
    d.frame_ticks = 0;
}

fn diag_tick_start(mut d: ResMut<CostDiag>) {
    d.tick_start = Some(std::time::Instant::now());
}

fn diag_tick_end(mut d: ResMut<CostDiag>, tree: Option<Res<avian3d::collider_tree::ColliderTreeDiagnostics>>, col: Option<Res<avian3d::collision::CollisionDiagnostics>>) {
    let Some(t0) = d.tick_start.take() else { return };
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    d.frame_fixed_ms += ms;
    d.frame_ticks += 1;
    if ms > d.tick_max {
        d.tick_max = ms;
        let f = |x: std::time::Duration| x.as_secs_f32() * 1000.0;
        d.tick_max_parts = [
            tree.as_ref().map_or(0.0, |t| f(t.optimize)),
            tree.as_ref().map_or(0.0, |t| f(t.update)),
            col.as_ref().map_or(0.0, |c| f(c.broad_phase)),
            col.as_ref().map_or(0.0, |c| f(c.narrow_phase)),
        ];
    }
}

fn diag_frame_end(mut d: ResMut<CostDiag>) {
    let Some(t0) = d.frame_start.take() else { return };
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    d.frames += 1;
    if ms > d.frame_max {
        (d.frame_max, d.frame_max_fixed, d.frame_max_ticks) = (ms, d.frame_fixed_ms, d.frame_ticks);
        // First -> PreUpdate mark, PreUpdate -> Update (the fixed loop runs in between), Update -> PostUpdate.
        let at = |m: Option<std::time::Instant>| m.map_or(0.0, |m| (m - t0).as_secs_f32() * 1000.0);
        let [a, b, c] = d.marks.map(at);
        d.frame_max_split = [a, b - a, c - b];
    }
    d.marks = [None; 3];
    let w = *d.window_start.get_or_insert_with(std::time::Instant::now);
    if w.elapsed().as_secs_f32() >= 5.0 {
        let p = d.tick_max_parts;
        info!(
            "transit diag: {} frames, worst frame {:.1} ms ({} fixed ticks = {:.1} ms, rest {:.1} ms; marks: to PreUpdate {:.1}, PreUpdate..Update incl. fixed {:.1}, Update..PostUpdate {:.1}) | worst tick {:.1} ms: collider tree optimise {:.1} / update {:.1}, broad {:.1}, narrow {:.1}",
            d.frames,
            d.frame_max,
            d.frame_max_ticks,
            d.frame_max_fixed,
            d.frame_max - d.frame_max_fixed,
            d.frame_max_split[0],
            d.frame_max_split[1],
            d.frame_max_split[2],
            d.tick_max,
            p[0],
            p[1],
            p[2],
            p[3]
        );
        *d = CostDiag { window_start: Some(std::time::Instant::now()), ..default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc156: a hold in a dungeon waits for its instance, not for the Overland's regions around its local feet; a
    /// respawn / escort out of a dungeon waits for the Overland's ground (its world switches a frame later).
    #[test]
    fn a_dungeon_hold_never_waits_for_overland_ground() {
        use shared::net::PlayerWorld;
        let on = shared::social::env_on("OPENHL_OVERLAND_EYES");
        let (ov, dg) = (PlayerWorld::Overland, PlayerWorld::Dungeon("DADA_Forgotten_Dungeon".into()));
        assert!(overland_ground(Some(&ov), None) && overland_ground(None, Some(TransitKind::Teleport)));
        assert_eq!(overland_ground(Some(&dg), Some(TransitKind::Rescue)), !on);
        assert_eq!(overland_ground(Some(&dg), Some(TransitKind::Dungeon)), !on);
        assert!(overland_ground(Some(&dg), Some(TransitKind::Respawn)) && overland_ground(Some(&dg), Some(TransitKind::Curfew)));
        // No streamed world: always in. A dungeon nobody built never holds.
        assert!(hold_ground_ready(None, None, Some(&dg), false, Vec3::ZERO));
        let inst = crate::dungeons::DungeonInstances::default();
        assert!(hold_ground_ready(None, Some(&inst), Some(&dg), false, Vec3::ZERO));
        assert!(hold_ground_ready(None, Some(&inst), Some(&ov), true, Vec3::ZERO));
    }

    /// rc156: the holds' systems that now read a body's world still initialise.
    #[test]
    fn world_aware_hold_systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((release_held, escalate_rescues, stuck_requests, fall_guard));
        s.initialize(&mut world).expect("hold systems initialise");
    }

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).insert_resource(TransitConfig { enabled: true }).add_systems(Update, sync_transit);
        app
    }

    /// M07: only the active jump's seq is accepted (no answering the next jump in advance).
    #[test]
    fn ready_only_for_the_active_jump() {
        let t = Transit { seq: 4, active: true, kind: TransitKind::Respawn, pin: Vec3::ZERO, dest: Vec3::ZERO, arrived: true };
        assert!(ack_accepted(Some(&t), 4));
        assert!(!ack_accepted(Some(&t), 5), "a pre-ack of the next jump");
        assert!(!ack_accepted(Some(&t), 3), "a stale ack");
        assert!(!ack_accepted(Some(&Transit { active: false, ..t }), 4), "no jump running");
        assert!(!ack_accepted(None, 4));
        let mut w = World::new();
        let mut sys = IntoSystem::into_system(receive_ready);
        sys.initialize(&mut w);
    }

    /// stab-1: standing still makes a spot safe; a fall into a hole probes, then a body below the
    /// world's floor or falling on foot for 15 s is rescued; flights and jumps never are.
    /// On foot, idle: `grounded` / `vy` as given, no input, no stuck ticks.
    fn walk(grounded: bool, vy: f32) -> Motion {
        Motion { grounded, vy, walking: true, swimming: false, in_water: false, input: false, stuck_ticks: 0 }
    }

    #[test]
    fn fall_guard_verdicts() {
        let mut g = FallGuard::default();
        let floor = Some(-200.0);
        let at = Vec3::new(412.0, 8.2, -757.0);
        for i in 0..40 {
            assert_eq!(g.step(i as f32 / 60.0, 1.0 / 60.0, at, walk(true, 0.0), floor), FallVerdict::Fine);
        }
        assert_eq!(g.safe, Some(at));
        // A jump's rise and apex: nothing.
        for i in 0..60 {
            assert_eq!(g.step(1.0 + i as f32 / 60.0, 1.0 / 60.0, at, walk(false, 3.0), floor), FallVerdict::Fine);
        }
        // Falling at -20 m/s: a probe after 0.6 s, at most every 0.25 s.
        let mut probes = 0;
        for i in 0..60 {
            if g.step(2.0 + i as f32 / 60.0, 1.0 / 60.0, at - Vec3::Y * i as f32, walk(false, -20.0), floor) == FallVerdict::Probe {
                probes += 1;
            }
        }
        assert!((1..=2).contains(&probes), "{probes} probes");
        assert_eq!(g.safe, Some(at), "a fall never moves the safe spot");
        assert!(matches!(g.step(3.0, 1.0 / 60.0, Vec3::new(0.0, -683.0, 0.0), walk(false, -20.0), floor), FallVerdict::Rescue(_)));
        // Broom flight far below nothing: only the floor applies.
        let mut f = FallGuard::default();
        let fly = Motion { walking: false, ..walk(false, -8.0) };
        for i in 0..2000 {
            assert_eq!(f.step(i as f32 / 60.0, 1.0 / 60.0, Vec3::new(0.0, 50.0, 0.0), fly, floor), FallVerdict::Fine);
        }
        // On foot, 15 s of falling with surfaces under it (an endless slide): rescued.
        let mut s = FallGuard::default();
        let rescued = (0..1000).any(|i| matches!(s.step(i as f32 / 60.0, 1.0 / 60.0, Vec3::ZERO, walk(false, -2.0), None), FallVerdict::Rescue(_)));
        assert!(rescued);
    }

    /// RC22 (the owner, Viaduct Courtyard lower terrace → 65 m into the harbour water, "can't
    /// move"): swimming far below the last footing, pushing and getting nowhere for 8 s is rescued
    /// to that footing; a swimmer who makes progress, or who lets go of the stick, never is.
    #[test]
    fn stranded_guard_rescues_a_swimmer_in_a_dead_end() {
        let dt = 1.0 / 60.0;
        let mut g = FallGuard::default();
        let terrace = Vec3::new(96.7, -4.0, -201.0);
        for i in 0..60 {
            g.step(i as f32 * dt, dt, terrace, walk(true, 0.0), None);
        }
        assert_eq!(g.safe, Some(terrace));
        let swim = Motion { grounded: false, vy: -0.07, walking: false, swimming: true, in_water: true, input: true, stuck_ticks: 0 };
        // Swimming along (2.5 m/s) for 20 s: fine.
        let mut t = 1.0;
        for i in 0..1200 {
            let p = Vec3::new(97.0 + 2.5 * i as f32 * dt, -69.3, -229.0);
            assert_eq!(g.step(t, dt, p, swim, None), FallVerdict::Fine, "swimming freely at {t:.1} s");
            t += dt;
        }
        // Against the dead end: rescued within 10 s (the 6 s trailing window + 3 s), to the terrace.
        let wall = Vec3::new(106.0, -69.3, -264.9);
        let mut rescued_at = None;
        for _ in 0..(15.0 / dt) as usize {
            if let FallVerdict::Rescue(_) = g.step(t, dt, wall, swim, None) {
                rescued_at = Some(t);
                break;
            }
            t += dt;
        }
        let at = rescued_at.expect("rescued") - 21.0;
        assert!(at >= WET_RESCUE_S && at <= WET_WINDOW_S + WET_RESCUE_S + TRAIL_SAMPLE_S + 0.2, "rescued after {at:.1} s");
        assert_eq!(g.rescue_target(wall), Some(terrace));
        // Idle in the same spot (no input): never.
        let mut idle = FallGuard { safe: Some(terrace), ..default() };
        let drift = Motion { input: false, ..swim };
        for i in 0..1800 {
            assert_eq!(idle.step(i as f32 * dt, dt, wall, drift, None), FallVerdict::Fine);
        }
        // Not far below the footing (a shallow pond under a 2 m bank), pushing into the bank and
        // getting nowhere: RC22 never rescued this (the drop rule needed 12 m); RC23 does — a
        // swimmer in a dead end is stranded whatever the drop — and the bank is the target.
        let mut pond = FallGuard { safe: Some(terrace), ..default() };
        let rescued = (0..1800).any(|i| matches!(pond.step(i as f32 * dt, dt, terrace - Vec3::Y * 2.0, swim, None), FallVerdict::Rescue(_)));
        assert!(rescued, "a swimmer pushing into a bank for 30 s is stranded");
        assert_eq!(pond.rescue_target(terrace - Vec3::Y * 2.0), Some(terrace));
        // The same swimmer not in water by the volumes' account and not far below: never (the
        // RC22 rule unchanged for a dry pit less than 12 m deep).
        let mut ledge = FallGuard { safe: Some(terrace), ..default() };
        let dry_slide = Motion { in_water: false, swimming: false, walking: true, ..swim };
        for i in 0..1800 {
            assert_eq!(ledge.step(i as f32 * dt, dt, terrace - Vec3::Y * 2.0, dry_slide, None), FallVerdict::Fine);
        }
    }

    /// RC23 (render-132 part 12): a `/tp` into the harbour released the Viewer on the seabed
    /// (y −77.8, surface −67.9); the server had no swim volume yet, so the body stood there on foot
    /// and the seabed became its "last safe footing"; it then walked the rising bed into the quay
    /// wall for 18 s with no rescue (the drop rule measured against the seabed). Now: footing in
    /// water never counts, a footing found to be wet once the volume is known is dropped, and a
    /// swimmer or bed-walker pushing without progress is stranded whatever the drop.
    #[test]
    fn water_is_never_footing_and_a_wet_dead_end_is_stranded() {
        let dt = 1.0 / 60.0;
        let terrace = Vec3::new(96.7, -4.0, -201.0);
        let seabed = Vec3::new(106.0, -77.8, -265.0);
        let quay = Vec3::new(107.4, -69.9, -233.1);
        // Standing on the seabed (walking, grounded, in water) for 3 s records no footing at all.
        let mut g = FallGuard::default();
        let bed = Motion { in_water: true, ..walk(true, 0.0) };
        for i in 0..180 {
            assert_eq!(g.step(i as f32 * dt, dt, seabed, bed, None), FallVerdict::Fine);
        }
        assert_eq!(g.safe, None, "a seabed is never a safe footing");
        // Walking the bed into the quay wall, pushing, no progress: stranded within 10 s (the 6 s
        // trailing window + 3 s), grounded or not, with no drop below any footing (there is none).
        let push = Motion { input: true, ..bed };
        let mut t = 3.0;
        let mut rescued = None;
        for _ in 0..(15.0 / dt) as usize {
            if let FallVerdict::Rescue(why) = g.step(t, dt, quay, push, None) {
                rescued = Some((t, why));
                break;
            }
            t += dt;
        }
        let (at, why) = rescued.expect("a seabed-walker in a dead end is rescued");
        assert!(why.contains("water"), "{why}");
        assert!(at - 3.0 >= WET_RESCUE_S && at - 3.0 <= WET_WINDOW_S + WET_RESCUE_S + TRAIL_SAMPLE_S + 0.2, "rescued after {:.1} s", at - 3.0);
        // No footing of its own: the caller falls back to the spawn / arrival spot.
        assert_eq!(g.rescue_target(quay), None);
        // A swimmer whose last dry footing is right beside the water (a quay 1 m up, not 12 m):
        // the old drop rule never fired; a wet dead end is still a dead end.
        let mut s = FallGuard::default();
        let dock = quay + Vec3::new(2.0, 1.0, 0.0);
        for i in 0..60 {
            s.step(i as f32 * dt, dt, dock, walk(true, 0.0), None);
        }
        assert_eq!(s.safe, Some(dock));
        let swim = Motion { grounded: false, vy: -0.07, walking: false, swimming: true, in_water: true, input: true, stuck_ticks: 0 };
        let mut t = 1.0;
        let mut rescued = None;
        for _ in 0..(15.0 / dt) as usize {
            if let FallVerdict::Rescue(_) = s.step(t, dt, quay, swim, None) {
                rescued = Some(t);
                break;
            }
            t += dt;
        }
        assert!(rescued.is_some(), "a swimmer pushing into a dead end is rescued even with a footing close above");
        assert_eq!(s.rescue_target(quay), Some(dock));
        // A swimmer making progress, or drifting without input, is never touched.
        let mut free = FallGuard { safe: Some(dock), ..default() };
        for i in 0..1200 {
            let p = Vec3::new(97.0 + 2.5 * i as f32 * dt, -69.3, -229.0);
            assert_eq!(free.step(i as f32 * dt, dt, p, swim, None), FallVerdict::Fine);
        }
        let drift = Motion { input: false, ..swim };
        for i in 0..1800 {
            assert_eq!(free.step(20.0 + i as f32 * dt, dt, quay, drift, None), FallVerdict::Fine);
        }
        // Wading on dry footing logic: a body in the shallows (in water, grounded) that then steps
        // out records the dry spot, not the wet one.
        let mut w = FallGuard::default();
        let shallows = Motion { in_water: true, ..walk(true, 0.0) };
        for i in 0..120 {
            w.step(i as f32 * dt, dt, quay, shallows, None);
        }
        for i in 120..180 {
            w.step(i as f32 * dt, dt, dock, walk(true, 0.0), None);
        }
        assert_eq!((w.safe, w.prev_safe), (Some(dock), None));
        // The water volume arrives late: a footing already recorded under its surface is dropped,
        // the dry one before it stays (and is the rescue target).
        let mut late = FallGuard { safe: Some(seabed), prev_safe: Some(terrace), ..default() };
        let wet = |p: Vec3| p.y < -67.9 && p.z < -220.0;
        late.forget_wet_footing(&wet);
        assert_eq!((late.safe, late.prev_safe), (Some(terrace), None));
        late.forget_wet_footing(&wet);
        assert_eq!((late.safe, late.prev_safe), (Some(terrace), None), "a dry footing is kept");
        let mut both = FallGuard { safe: Some(seabed), prev_safe: Some(seabed - Vec3::X * 3.0), ..default() };
        both.forget_wet_footing(&wet);
        assert_eq!((both.safe, both.prev_safe), (None, None));
    }

    /// RC24 (render-133 part 12 / B, SEA/server.log): the gate's Viewer swam the harbour from
    /// (106.0, −69.3, −245.4) at 2.5 m/s to (110.8, −68.9, −230.7) at 1.2 m/s, stopped against the
    /// quay at (111.3, −69.3, −230.7) treading at 0.1 m/s (buoyancy jitter), and its `run jog 180 25`
    /// step ran out ~7 s later (`Swim (Hover)` = stick released). The RC23 rule needed 8 s of
    /// pushing plus up to two 3 s windows, so no rescue fired. Now: with the stick held, a swimmer
    /// whose feet move under 1 m over 6 s is rescued within 10 s of hitting the dead end, jitter
    /// and all, to its last dry footing; one who lets go first never is.
    #[test]
    fn stranded_rule_reproduces_render_133_harbour_numbers() {
        let dt = 1.0 / 60.0;
        let terrace = Vec3::new(96.7, -4.0, -201.0);
        let wall = Vec3::new(111.3, -69.3, -230.7);
        let swim = Motion { grounded: false, vy: -0.07, walking: false, swimming: true, in_water: true, input: true, stuck_ticks: 0 };
        // The gate's last 10 s of swimming (20:26:45 → 20:26:55), then the wall.
        let (a, b) = (Vec3::new(106.0, -69.3, -245.4), Vec3::new(110.8, -68.9, -230.7));
        let approach = |g: &mut FallGuard| -> f32 {
            let mut t = 0.0;
            for i in 0..600 {
                assert_eq!(g.step(t, dt, a.lerp(b, i as f32 / 600.0), swim, None), FallVerdict::Fine, "swimming the harbour at {t:.1} s");
                t += dt;
            }
            t
        };
        // Treading water at the quay: ~0.1 m/s of buoyancy / sway, no net movement.
        let tread = |t: f32| wall + Vec3::new(0.05 * (t * 3.0).sin(), 0.1 * (t * 2.0).sin(), 0.05 * (t * 2.3).cos());
        let mut g = FallGuard { safe: Some(terrace), ..default() };
        let hit = approach(&mut g);
        let (mut t, mut rescued_at) = (hit, None);
        for _ in 0..(20.0 / dt) as usize {
            if let FallVerdict::Rescue(why) = g.step(t, dt, tread(t), swim, None) {
                assert!(why.contains("stranded in water"), "{why}");
                rescued_at = Some(t);
                break;
            }
            t += dt;
        }
        let at = rescued_at.expect("rescued") - hit;
        assert!(at <= 10.0, "rescued {at:.1} s after reaching the quay (must be within 10 s)");
        assert!(at >= WET_RESCUE_S, "rescued after only {at:.1} s");
        assert_eq!(g.rescue_target(wall), Some(terrace), "to the dry terrace");
        // The gate's own bot: the stick dropped ~7 s after the wall. Never rescued, nothing lingers.
        let mut short = FallGuard { safe: Some(terrace), ..default() };
        let mut t = approach(&mut short);
        for _ in 0..(7.0 / dt) as usize {
            assert_eq!(short.step(t, dt, tread(t), swim, None), FallVerdict::Fine, "pushing for 7 s at {:.1} s", t - 10.0);
            t += dt;
        }
        let drift = Motion { input: false, ..swim };
        for _ in 0..(30.0 / dt) as usize {
            assert_eq!(short.step(t, dt, tread(t), drift, None), FallVerdict::Fine);
            t += dt;
        }
        // A gamepad half-stick is a held stick (was |stick| > 0.5 only).
        let half = shared::PlayerInput { move_dir: Vec2::new(0.0, 0.3), ..default() };
        assert!(half.world_move().length_squared() > INPUT_HELD_SQ);
        assert!(shared::PlayerInput::default().world_move().length_squared() <= INPUT_HELD_SQ);
    }

    /// Wedged on foot: pushing with the unstick cycling and no progress for 4 s rescues to the
    /// previous footing when the latest one is where the body is wedged; pushing into a plain wall
    /// (the sweep takes the motion away, no stuck ticks) never does.
    #[test]
    fn stuck_guard_rescues_a_wedged_walker() {
        let dt = 1.0 / 60.0;
        let mut g = FallGuard::default();
        let (a, b) = (Vec3::new(0.0, 8.0, 0.0), Vec3::new(5.0, 8.0, 0.0));
        for i in 0..60 {
            g.step(i as f32 * dt, dt, a, walk(true, 0.0), None);
        }
        for i in 60..120 {
            g.step(i as f32 * dt, dt, b, walk(true, 0.0), None);
        }
        assert_eq!((g.safe, g.prev_safe), (Some(b), Some(a)));
        let wedged = b + Vec3::X * 0.2;
        let push = |ticks: u16| Motion { input: true, stuck_ticks: ticks, ..walk(true, 0.0) };
        let mut t = 2.0;
        let mut rescued = None;
        for i in 0..(12.0 / dt) as usize {
            // The shared unstick cycles its 45-tick counter.
            if let FallVerdict::Rescue(_) = g.step(t, dt, wedged, push((i % 45 + 1) as u16), None) {
                rescued = Some(t);
                break;
            }
            t += dt;
        }
        // The trailing window still sees the walk to `b` for up to 3 s: 4 s after that.
        let at = rescued.expect("rescued") - 2.0;
        assert!(at >= STUCK_RESCUE_S && at <= STUCK_RESCUE_S + PROGRESS_WINDOW_S + TRAIL_SAMPLE_S + 0.2, "rescued after {at:.1} s");
        // The latest footing is 20 cm away: the one before it is the target.
        assert_eq!(g.rescue_target(wedged), Some(a));
        // A wall: the sweep leaves no wanted motion, so no stuck ticks — never rescued.
        let mut w = FallGuard { safe: Some(b), ..default() };
        for i in 0..1800 {
            assert_eq!(w.step(i as f32 * dt, dt, wedged, push(0), None), FallVerdict::Fine);
        }
    }

    /// Gameplay v8 (G42): a safe footing belongs to one world; a rescue in a dungeon without one
    /// goes to the dungeon's arrival spot, never the Overland's coordinates.
    #[test]
    fn fall_guard_footing_is_per_world() {
        use shared::net::PlayerWorld;
        let (ov, dg) = (PlayerWorld::Overland, PlayerWorld::Dungeon("Cairn_Dungeon_13".into()));
        assert_ne!(world_tag(Some(&ov)), world_tag(Some(&dg)));
        assert_eq!(world_tag(None), world_tag(Some(&ov)));
        let spawn = Some(Vec3::new(1.0, 2.0, 3.0));
        let any = |_: Vec3| true;
        assert_eq!(fallback_footing(Some(&dg), spawn, &[], Vec3::ZERO, &any), Vec3::ZERO);
        assert_eq!(fallback_footing(Some(&ov), spawn, &[], Vec3::ZERO, &any), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(fallback_footing(None, None, &[], Vec3::ZERO, &any), Vec3::ZERO);
    }

    /// rc149: a rescue with no footing in a dungeon goes to that world's arrival spot (none known: its origin); the
    /// Overland keeps its Floo / spawn fallback.
    #[test]
    fn dungeon_rescue_fallback_is_its_arrival() {
        use shared::net::PlayerWorld;
        let inst = crate::dungeons::DungeonInstances::default();
        let dg = PlayerWorld::Dungeon("Cairn_Dungeon_8".into());
        let spawn = Some(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(world_fallback(Some(&dg), Some(&inst), spawn, &[], Vec3::ZERO, &|_| true), Vec3::ZERO, "unbuilt: the origin");
        assert_eq!(world_fallback(Some(&PlayerWorld::Overland), Some(&inst), spawn, &[], Vec3::ZERO, &|_| true), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(world_fallback(Some(&dg), None, spawn, &[], Vec3::ZERO, &|_| true), Vec3::ZERO);
    }

    fn flame(name: &str, pos: Vec3) -> crate::floo::FlooPoint {
        crate::floo::FlooPoint { name: name.to_owned(), world_name: "Hogwarts".to_owned(), pos, yaw: 0.0, is_floo: true }
    }

    /// rc89: without a safe footing (or in a rescue loop) the Overland fallback is the nearest Floo
    /// flame whose ground is in, else the spawn; a dungeon keeps its arrival spot.
    #[test]
    fn fallback_is_the_nearest_loaded_floo_then_the_spawn() {
        use shared::net::PlayerWorld;
        let spawn = Some(Vec3::new(0.0, 0.0, 0.0));
        let flames = [flame("Near", Vec3::new(-80.0, -33.0, -270.0)), flame("Far", Vec3::new(300.0, 11.0, -785.0))];
        let feet = Vec3::new(-75.0, -40.0, -265.0);
        assert_eq!(fallback_footing(Some(&PlayerWorld::Overland), spawn, &flames, feet, &|_| true), flames[0].pos);
        // The near flame's ground is not in: the next loaded one.
        let near_out = |p: Vec3| p.x > 0.0;
        assert_eq!(fallback_footing(None, spawn, &flames, feet, &near_out), flames[1].pos);
        // Nothing loaded: the spawn (kept loaded from boot).
        assert_eq!(fallback_footing(None, spawn, &flames, feet, &|_| false), Vec3::ZERO);
        assert_eq!(fallback_footing(Some(&PlayerWorld::Dungeon("Cairn_Dungeon_8".into())), spawn, &flames, feet, &|_| true), Vec3::ZERO);
    }

    /// rc89: the kill plane under a point is its column's lowest region minus the margin; a column
    /// no region covers falls back to the world's lowest.
    #[test]
    fn kill_plane_follows_the_region_under_the_point() {
        use shared::worldcol::{Region, WorldIndex};
        let region = |key: &str, kind: &str, b: (Vec3, Vec3)| Region { key: key.into(), kind: kind.into(), always_loaded: false, bounds: Some(b), detail: None };
        let index = WorldIndex {
            dir: std::path::PathBuf::new(),
            regions: vec![
                region("castle", "castle_wing", (Vec3::new(-100.0, -60.0, -100.0), Vec3::new(100.0, 80.0, 100.0))),
                region("lake", "overland_tile", (Vec3::new(500.0, -400.0, 500.0), Vec3::new(700.0, 50.0, 700.0))),
                region("sky", "global", (Vec3::splat(-9000.0), Vec3::splat(9000.0))),
            ],
            player_start: None,
            origin_ue_cm: [0.0; 3],
        };
        let k = KillPlanes::new(&index);
        assert_eq!(k.at(Vec3::new(10.0, 0.0, 10.0), 100.0), Some(-160.0), "under the castle");
        assert_eq!(k.at(Vec3::new(600.0, 0.0, 600.0), 100.0), Some(-500.0), "over the lake");
        assert_eq!(k.at(Vec3::new(3000.0, 0.0, 3000.0), 100.0), Some(-500.0), "nowhere: the world's lowest");
        assert_eq!(KillPlanes::default().at(Vec3::ZERO, 100.0), None);
        // A body fallen under the castle is out of the world well before the lake's depth.
        let mut g = FallGuard::default();
        assert!(matches!(g.step(0.0, 1.0 / 60.0, Vec3::new(10.0, -170.0, 10.0), walk(false, -20.0), k.at(Vec3::new(10.0, -170.0, 10.0), 100.0)), FallVerdict::Rescue(_)));
    }

    /// rc89: saves write the last safe footing while the body falls (or is below the kill plane),
    /// the body's own position otherwise; a third rescue within a minute is a loop.
    #[test]
    fn unsafe_bodies_save_their_footing_and_rescue_loops_are_seen() {
        let mut g = FallGuard::default();
        let at = Vec3::new(-75.8, -33.6, -266.3);
        for i in 0..40 {
            g.step(i as f32 / 60.0, 1.0 / 60.0, at, walk(true, 0.0), None);
        }
        assert!(!g.unsafe_to_save(at, Some(-200.0)));
        for i in 0..90 {
            g.step(1.0 + i as f32 / 60.0, 1.0 / 60.0, at - Vec3::Y * (i as f32 * 0.3), walk(false, -18.0), None);
        }
        assert!(g.unsafe_to_save(at - Vec3::Y * 27.0, Some(-200.0)), "1.5 s into a fall");
        assert!(g.unsafe_to_save(Vec3::new(0.0, -300.0, 0.0), Some(-200.0)), "below the kill plane");
        assert_eq!(g.safe, Some(at));
        assert!(!g.note_rescue(10.0) && !g.note_rescue(30.0));
        assert!(g.note_rescue(50.0), "three within a minute");
        let mut h = FallGuard::default();
        assert!(!h.note_rescue(10.0) && !h.note_rescue(80.0) && !h.note_rescue(150.0), "spread out: no loop");
    }

    /// rc89: a walking body whose capsule stays inside a solid is rescued after INSIDE_SOLID_S;
    /// one standing on the floor beside it never is. Runs `fall_guard` itself in a World.
    #[test]
    fn inside_solid_geometry_is_rescued() {
        let mut app = fall_app(&[(Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0)), (Collider::cuboid(4.0, 4.0, 4.0), Vec3::new(10.0, 2.0, 0.0))]);
        let inside = player_at(&mut app, Vec3::new(10.0, 0.5, 0.0));
        let beside = player_at(&mut app, Vec3::new(-5.0, 0.0, 0.0));
        for _ in 0..200 {
            app.update();
        }
        assert!(app.world().get::<TpHold>(inside).is_some(), "inside the block: rescued");
        assert!(app.world().get::<TpHold>(beside).is_none(), "on the floor: left alone");
    }

    /// rc174 (Grand Staircase Tower floo): a body the walk stopped with its head against an overhang (1 cm into
    /// the slab, inside the walk's skin) is not inside solid geometry and never rescued; one 10 cm into a wall is.
    #[test]
    fn head_against_an_overhang_is_not_inside_solid() {
        let head = FLOAT_HEIGHT + shared::movement::COLLIDER_HEIGHT * 0.5;
        let floor = (Collider::cuboid(40.0, 1.0, 40.0), Vec3::new(0.0, -0.5, 0.0));
        let slab = (Collider::cuboid(4.0, 1.0, 4.0), Vec3::new(10.0, head - 0.01 + 0.5, 0.0));
        let wall = (Collider::cuboid(4.0, 4.0, 4.0), Vec3::new(-10.0, 2.0, 0.0));
        let mut app = fall_app(&[floor, slab, wall]);
        let under = player_at(&mut app, Vec3::new(10.0, 0.0, 0.0));
        let into = player_at(&mut app, Vec3::new(-7.75, 0.0, 0.0));
        for _ in 0..200 {
            app.update();
        }
        assert!(app.world().get::<TpHold>(under).is_none(), "head against the overhang: left alone");
        assert!(app.world().get::<TpHold>(into).is_some(), "10 cm into the wall: rescued");
    }

    /// rc174: footings from before a journey are forgotten (a rescue right after a floo trip never goes back to where
    /// it started), and walking on keeps the previous footing about 2 m back (not wherever the last 2 m step was).
    #[test]
    fn footing_history_starts_again_after_a_journey_and_follows_a_walk() {
        let mut g = FallGuard::default();
        let start = Vec3::new(28.2, 49.0, -135.3);
        g.record_footing(start);
        g.record_footing(start + Vec3::X * 3.0);
        assert_eq!(g.prev_safe, Some(start));
        g.journeyed = true;
        let arrival = Vec3::new(84.4, 50.0, -130.0);
        for i in 0..10 {
            g.record_footing(arrival + Vec3::new(-0.1, 0.0, -0.15) * i as f32);
        }
        assert!(g.prev_safe.is_none_or(|p| p.distance(arrival) < 2.0), "{:?}", g.prev_safe);
        assert!(g.rescue_target(arrival + Vec3::new(-1.0, 0.0, -1.5)).is_some_and(|t| t.distance(arrival) < 3.0));
        // A 20 m walk in 0.5 m steps: the previous footing is 2-3 m back.
        let mut w = FallGuard::default();
        for i in 0..=40 {
            w.record_footing(Vec3::X * 0.5 * i as f32);
        }
        let d = w.prev_safe.map(|p| p.distance(Vec3::X * 20.0));
        assert!(d.is_some_and(|d| (2.0..=3.0).contains(&d)), "{d:?}");
    }

    /// rc93 held guard: falling by the controller's account with the feet staying put is rescued
    /// after HELD_RESCUE_S; a real fall (moving down), a jump and standing never are.
    #[test]
    fn held_in_the_air_is_rescued_a_real_fall_is_not() {
        let held = HELD_RESCUE_S.get();
        if held <= 0.0 {
            return;
        }
        let floor = Some(-200.0);
        let dt = 1.0 / 60.0;
        // The owner's last grounded spot, then their stuck spot on `UpperMiddle` (log 12:57:45).
        let safe = Vec3::new(85.97, 17.0, -116.46);
        let stuck = Vec3::new(87.82, 17.09, -112.79);
        let mut g = FallGuard::default();
        for i in 0..60 {
            assert_eq!(g.step(i as f32 * dt, dt, safe, walk(true, 0.0), floor), FallVerdict::Fine);
        }
        assert_eq!(g.safe, Some(safe));
        // Held: vy -5..-6.5, the feet bobbing 0.1 m, no input (the owner had opened a menu).
        let mut rescued_at = None;
        for i in 0..(60.0 * (held + 3.0)) as usize {
            let t = 1.0 + i as f32 * dt;
            let bob = Vec3::Y * 0.1 * ((i / 30) % 2) as f32;
            match g.step(t, dt, stuck - bob, walk(false, -5.5), floor) {
                FallVerdict::Rescue(why) => {
                    assert_eq!(why, "held in the air (falling, not moving)");
                    rescued_at = Some(t - 1.0);
                    break;
                }
                // (the void probe: `fall_guard` finds the stair under the body and carries on)
                FallVerdict::Fine | FallVerdict::Probe => {}
            }
        }
        let at = rescued_at.expect("a held body is rescued");
        assert!(at >= held - 0.1 && at <= held + 1.0, "rescued after {at:.2} s (HELD_RESCUE_S {held})");
        assert_eq!(g.rescue_target(stuck), Some(safe), "back to the last safe footing");
        // A real fall of the same length: moving down the whole time, never "held".
        let mut f = FallGuard::default();
        for i in 0..(60.0 * (held + 3.0)) as usize {
            let t = i as f32 * dt;
            let v = f.step(t, dt, stuck - Vec3::Y * 5.5 * t, walk(false, -5.5), floor);
            assert!(!matches!(v, FallVerdict::Rescue(_)), "a fall at {t:.2} s: {v:?}");
        }
        // Jumping on the spot for 20 s (0.7 s hops): never.
        let mut j = FallGuard::default();
        for i in 0..1200 {
            let t = i as f32 * dt;
            let ph = (t % 0.9) / 0.7;
            let (grounded, y, vy) = if ph < 1.0 { (false, 4.0 * ph * (1.0 - ph) * 1.1, 6.0 - 12.0 * ph) } else { (true, 0.0, 0.0) };
            assert_eq!(j.step(t, dt, safe + Vec3::Y * y, walk(grounded, vy), floor), FallVerdict::Fine, "jumping at {t:.2} s");
        }
    }

    /// rc93, `fall_guard` itself in a World at the owner's stuck position: a body the controller
    /// reports falling at (87.82, 17.1, -112.79) that goes nowhere is put back on its last safe
    /// footing (the y 17 landing it came from) through the ordinary rescue hold.
    #[test]
    fn a_body_held_on_the_stairs_is_put_back_on_its_footing() {
        if HELD_RESCUE_S.get() <= 0.0 {
            return;
        }
        // The y 17 landing (top at y 17) south-west of the flight; nothing under the stuck spot.
        let mut app = fall_app(&[(Collider::cuboid(6.0, 1.0, 6.0), Vec3::new(84.0, 16.5, -117.0))]);
        let safe = Vec3::new(85.97, 17.0, -116.46);
        let p = player_at(&mut app, safe);
        for _ in 0..90 {
            app.update();
        }
        assert!(app.world().get::<FallGuard>(p).unwrap().safe.is_some_and(|s| s.distance(safe) < 0.05), "the landing is its safe footing");
        let stuck = Vec3::new(87.82, 17.09, -112.79) + Vec3::Y * FLOAT_HEIGHT;
        {
            let mut e = app.world_mut().entity_mut(p);
            e.insert((Position(stuck), Transform::from_translation(stuck)));
            let mut l = e.get_mut::<shared::movement::Locomotion>().unwrap();
            l.grounded = false;
            l.vertical_speed = -5.5;
        }
        let frames = (60.0 * (HELD_RESCUE_S.get() + 1.5)) as usize;
        let mut hold = None;
        for _ in 0..frames {
            app.update();
            if let Some(h) = app.world().get::<TpHold>(p) {
                hold = Some(h.feet);
                break;
            }
        }
        let to = hold.expect("held on the stairs: rescued");
        assert!(to.distance(safe) < 0.6, "back on the landing it came from: {to:?}");
    }

    /// A physics app with static `bodies` and the fall guard (and its resources).
    fn fall_app(bodies: &[(Collider, Vec3)]) -> App {
        use bevy::{asset::AssetPlugin, time::TimeUpdateStrategy, transform::TransformPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(std::time::Duration::from_secs_f64(1.0 / 60.0)))
            .add_systems(Update, fall_guard);
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        for (c, at) in bodies {
            app.world_mut().spawn((RigidBody::Static, c.clone(), Transform::from_translation(*at)));
        }
        app
    }

    /// A placed walking player standing (grounded) with its feet at `feet`, a few frames in.
    fn player_at(app: &mut App, feet: Vec3) -> Entity {
        let body = feet + Vec3::Y * FLOAT_HEIGHT;
        let loco = shared::movement::Locomotion { grounded: true, ..Default::default() };
        let sp = ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(900 + feet.x.abs() as u64), placed: true, spawned_at: 0.0, cell: None };
        app.world_mut().spawn((sp, Position(body), Transform::from_translation(body), loco, FallGuard::default())).id()
    }

    /// rc150 (Cav_Dungeon_06): a pose with room at the floor but none where the floating body rests (a 0.13 m ledge
    /// under half the footprint, rock from 1.90 m) is no footing, no clear landing and no arrival; the loaded-collider
    /// test and the collider-list test (`dungeons::arrival_for`) agree everywhere on the same geometry; and a rescue's
    /// landing never goes back within RESCUE_MIN_M of where the body was rescued from.
    #[test]
    fn standing_room_is_one_test_and_rescues_leave_the_spot() {
        use bevy::ecs::system::RunSystemOnce;
        let cols: Vec<(Collider, Transform)> = vec![
            (Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(0.0, -0.5, 0.0)),
            (Collider::cuboid(2.0, 0.13, 4.0), Transform::from_xyz(1.1, 0.065, 0.0)),
            (Collider::cuboid(6.0, 1.0, 6.0), Transform::from_xyz(0.0, 2.4, 0.0)),
        ];
        let mut app = fall_app(&cols.iter().map(|(c, tf)| (c.clone(), tf.translation)).collect::<Vec<_>>());
        for _ in 0..4 {
            app.update();
        }
        let q = |app: &mut App, p: Vec3| {
            app.world_mut()
                .run_system_once(move |s: SpatialQuery| {
                    let f = SpatialQueryFilter::default();
                    (shared::worldcol::capsule_blocked(&s, &f, &|_| false, p), shared::worldcol::standing_blocked(&s, &f, &|_| false, p), footing_ok(&s, &f, &|_| false, p))
                })
                .expect("spatial")
        };
        let pocket = Vec3::ZERO;
        assert_eq!(q(&mut app, pocket), (false, true, false), "room at the floor, none where the body rests");
        let open = Vec3::new(-6.0, 0.0, 0.0);
        assert_eq!(q(&mut app, open), (false, false, true));
        for x in [-6.0f32, -3.5, -1.0, -0.3, 0.0, 0.3, 2.0, 3.5, 6.0] {
            let p = Vec3::new(x, 0.0, 0.0);
            assert_eq!(q(&mut app, p).1, shared::worldcol::standing_blocked_in(&cols, p), "both backends at {p}");
        }
        // The release's clearance moves a landing out of the pocket.
        let placed = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| shared::worldcol::clear_feet(&s, &SpatialQueryFilter::default(), &|_| false, pocket, shared::worldcol::CLEAR_SEARCH_RADIUS_M))
            .expect("spatial");
        match placed {
            Placement::Moved { feet, .. } => assert!(!q(&mut app, feet).1, "{feet}"),
            other => panic!("expected a move out of the pocket, got {other:?}"),
        }
        // Rescued from `open` with a target 0.2 m away: elsewhere, at least RESCUE_MIN_M off, a real footing.
        let near = open + Vec3::X * 0.2;
        let away = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| away_from_rescue(&s, &SpatialQueryFilter::default(), &|_| false, near, Some(open)))
            .expect("spatial")
            .expect("another footing");
        assert!(away.distance(open) >= RESCUE_MIN_M && q(&mut app, away).2, "{away}");
        let far = open + Vec3::X * 3.0;
        assert_eq!(app.world_mut().run_system_once(move |s: SpatialQuery| away_from_rescue(&s, &SpatialQueryFilter::default(), &|_| false, far, Some(open))).expect("spatial"), None, "a target away from it stays");
        assert_eq!(app.world_mut().run_system_once(move |s: SpatialQuery| away_from_rescue(&s, &SpatialQueryFilter::default(), &|_| false, near, None)).expect("spatial"), None, "not a rescue");
    }

    /// Startup-conflict rule: the systems that share a world with physics initialise.
    #[test]
    fn fall_guard_and_release_initialise() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true });
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.update();
        let w = app.world_mut();
        w.run_system_once(add_fall_guard).expect("add_fall_guard params valid");
        w.run_system_once(fall_guard).expect("fall_guard params valid");
        w.run_system_once(release_held).expect("release_held params valid");
    }

    /// A `/tp` onto a Great Hall-like table edge (target on the floor, the capsule in the table and
    /// its bench) releases the body clear of both, on the floor beside them, not inside; a `/tp` to
    /// open floor lands exactly where asked.
    #[test]
    fn tp_into_a_table_lands_clear() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        w.spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, -0.5, 0.0)));
        // Table: 8 x 1.1 m, top at 0.78 m; benches 0.35 m wide, seats at 0.45 m, either side.
        w.spawn((RigidBody::Static, Collider::cuboid(8.0, 0.78, 1.1), Transform::from_xyz(0.0, 0.39, 0.0)));
        for z in [-1.0, 1.0] {
            w.spawn((RigidBody::Static, Collider::cuboid(8.0, 0.45, 0.35), Transform::from_xyz(0.0, 0.225, z)));
        }
        // HL's invisible blocker over the table (no walking on it), up to 3.4 m: a probe 2 m over
        // a target on the table's line starts inside it.
        w.spawn((RigidBody::Static, Collider::cuboid(8.0, 2.62, 1.1), Transform::from_xyz(0.0, 0.78 + 1.31, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let start = |w: &mut World, feet: Vec3| {
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            w.spawn((TpHold { feet, since: -10.0 }, Position(body), Transform::from_translation(body), LinearVelocity::ZERO)).id()
        };
        // Between the table edge and its bench: the floor is there (the down-ray finds it), but the
        // capsule overlaps both, and the old release put the body there anyway.
        let table = start(app.world_mut(), Vec3::new(1.0, 0.0, 0.7));
        let open = start(app.world_mut(), Vec3::new(5.0, 0.0, 6.0));
        let centre = start(app.world_mut(), Vec3::new(-2.0, 0.0, 0.1));
        app.world_mut().run_system_once(release_held).expect("release_held");
        app.update();
        let c = app.world().get::<Position>(centre).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        assert!(c.y.abs() < 0.05 && c.z.abs() >= 1.175, "a target on the table's line lands on the floor beside it, not in / on the blocker: {c}");
        for e in [table, open, centre] {
            assert!(app.world().get::<TpHold>(e).is_none(), "released");
        }
        let feet = |w: &World, e: Entity| w.get::<Position>(e).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let (t, o) = (feet(app.world(), table), feet(app.world(), open));
        assert!((o - Vec3::new(5.0, 0.0, 6.0)).length() < 0.02, "open floor: as asked, {o}");
        // Clear: on the floor beyond the bench (|z| >= 1.175 + capsule), or on the table top.
        // (The capsule's rounded bottom clears the bench's top edge a little before its full radius.)
        let on_floor_clear = t.y.abs() < 0.05 && t.z.abs() >= 1.175;
        assert!(on_floor_clear, "landed clear of the table and bench: {t}");
        assert!(t.distance(Vec3::new(1.0, 0.0, 0.7)) <= CLEAR_SEARCH_RADIUS_M + 0.01);
        let blocked = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| shared::worldcol::capsule_blocked(&s, &SpatialQueryFilter::default(), &|x| x == table, t))
            .expect("spatial");
        assert!(!blocked, "the released capsule overlaps nothing");
    }

    /// RC31: the direct world's start is the world origin placeholder (0, 0, 0); with the ground 15 m
    /// below (or 12 m above) it, the near probe finds nothing and the column search lands it on the
    /// real floor; with no floor at all it stays `None` (placed as before, with the warning).
    #[test]
    fn placeholder_start_finds_the_floor_in_its_column() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let floor_at = |y: f32| {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
                .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
            app.init_asset::<Mesh>();
            app.finish();
            app.cleanup();
            if let Some(y) = y.is_finite().then_some(y) {
                app.world_mut().spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, y - 0.5, 0.0)));
            }
            for _ in 0..4 {
                app.update();
            }
            app.world_mut().run_system_once(|s: SpatialQuery| column_floor(&s, &SpatialQueryFilter::default(), &|_| false, Vec3::ZERO)).expect("spatial")
        };
        assert!(floor_at(-15.0).is_some_and(|y| (y + 15.0).abs() < 0.01), "ground far below the origin");
        assert!(floor_at(12.0).is_some_and(|y| (y - 12.0).abs() < 0.01), "the origin under the ground");
        assert_eq!(floor_at(f32::NAN), None, "no floor at all");
    }

    /// render-128: a `/tp` 2.45 m over the Great Hall's floor on a table's line (the near probe
    /// starts *above* the invisible blocker, 3.4 m up, and hit its top) used to release the body
    /// standing on the blocker in mid-air with no placement at all. It lands on the floor beside
    /// the table and bench now; a target over open floor still drops straight down.
    #[test]
    fn tp_over_a_table_blocker_lands_on_the_floor() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        w.spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, -0.5, 0.0)));
        w.spawn((RigidBody::Static, Collider::cuboid(8.0, 0.78, 1.1), Transform::from_xyz(0.0, 0.39, 0.0)));
        for z in [-1.0, 1.0] {
            w.spawn((RigidBody::Static, Collider::cuboid(8.0, 0.45, 0.35), Transform::from_xyz(0.0, 0.225, z)));
        }
        w.spawn((RigidBody::Static, Collider::cuboid(8.0, 2.62, 1.1), Transform::from_xyz(0.0, 0.78 + 1.31, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let start = |w: &mut World, feet: Vec3| {
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            w.spawn((TpHold { feet, since: -10.0 }, Position(body), Transform::from_translation(body), LinearVelocity::ZERO)).id()
        };
        let over_table = start(app.world_mut(), Vec3::new(-2.0, 2.45, 0.1));
        let over_floor = start(app.world_mut(), Vec3::new(5.0, 2.45, 6.0));
        app.world_mut().run_system_once(release_held).expect("release_held");
        app.update();
        let feet = |w: &World, e: Entity| w.get::<Position>(e).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let (t, o) = (feet(app.world(), over_table), feet(app.world(), over_floor));
        assert!(t.y.abs() < 0.05 && t.z.abs() >= 1.175, "on the floor beside the table and bench, not on the blocker (3.4) or the bench: {t}");
        assert!((o - Vec3::new(5.0, 0.0, 6.0)).length() < 0.02, "open floor: straight down, {o}");
        let blocked = app
            .world_mut()
            .run_system_once(move |s: SpatialQuery| shared::worldcol::capsule_blocked(&s, &SpatialQueryFilter::default(), &|x| x == over_table, t))
            .expect("spatial");
        assert!(!blocked, "the released capsule overlaps nothing");
    }

    /// A physics app with a floor (top y = 0) and, when `slit`, a 0.2 m seam in it along x = 0 (Hogsmeade's street
    /// collision at (28.7, -50.4, -560.3): no surface at all in that column); a tall blocker (3 m, the Great Hall's
    /// table blockers) over x -4..4, z -0.5..0.5.
    fn placement_app(enabled: bool, slit: bool) -> App {
        use std::time::Duration;

        use bevy::time::TimeUpdateStrategy;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        if slit {
            w.spawn((RigidBody::Static, Collider::cuboid(19.9, 1.0, 40.0), Transform::from_xyz(-10.05, -0.5, 0.0)));
            w.spawn((RigidBody::Static, Collider::cuboid(19.9, 1.0, 40.0), Transform::from_xyz(10.05, -0.5, 0.0)));
        } else {
            w.spawn((RigidBody::Static, Collider::cuboid(40.0, 1.0, 40.0), Transform::from_xyz(0.0, -0.5, 0.0)));
            w.spawn((RigidBody::Static, Collider::cuboid(8.0, 3.0, 1.0), Transform::from_xyz(0.0, 1.5, 0.0)));
        }
        for _ in 0..4 {
            app.update();
        }
        app
    }

    /// A player held at `feet` by a console `/tp` from `from` (its client answered the jump).
    fn tp_player(w: &mut World, feet: Vec3, from: Vec3, n: u64) -> Entity {
        let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let t = Transit { seq: 1, active: true, kind: TransitKind::Teleport, pin: feet, dest: feet, arrived: true };
        w.spawn((
            ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(n), placed: true, spawned_at: 0.0, cell: None },
            TpHold { feet, since: -10.0 },
            TransitKindTag(TransitKind::Teleport),
            TransitFrom(from),
            t,
            ClientAck(1),
            Position(body),
            Transform::from_translation(body),
            LinearVelocity::ZERO,
        ))
        .id()
    }

    fn feet_of(w: &World, e: Entity) -> Vec3 {
        w.get::<Position>(e).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05)
    }

    /// Trailer shoot: `/tp A 143.7 11.1 -94` and `/tp B 144.5 11.1 -95` (both targets in the Great Hall's table
    /// blocker) put both players on the one free spot nearest to them, 0.18 m apart, inside each other. Each now
    /// lands on its own free spot; a `/tp` to open floor lands exactly where asked, also beside another player.
    #[test]
    fn two_tps_into_a_blocker_land_apart_and_open_floor_lands_exactly() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = placement_app(false, false);
        let w = app.world_mut();
        let start = Vec3::new(10.0, 0.0, 10.0);
        let a = tp_player(w, Vec3::new(0.0, 0.0, 0.2), start, 1);
        let b = tp_player(w, Vec3::new(0.4, 0.0, 0.3), start, 2);
        let open = tp_player(w, Vec3::new(5.3, 0.0, 6.7), start, 3);
        // Someone already stands 1 m from the next target: the target is still free, so it is kept.
        let bystander = Vec3::new(-6.0, 0.0, 6.0);
        w.spawn((ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(4), placed: true, spawned_at: 0.0, cell: None }, Position(bystander + Vec3::Y * FLOAT_HEIGHT)));
        let beside = tp_player(w, bystander + Vec3::X, start, 5);
        w.run_system_once(release_held).expect("release_held");
        let w = app.world();
        for e in [a, b, open, beside] {
            assert!(w.get::<TpHold>(e).is_none(), "released");
        }
        let (fa, fb) = (feet_of(w, a), feet_of(w, b));
        assert!(fa.y.abs() < 0.05 && fb.y.abs() < 0.05, "on the floor: {fa} {fb}");
        assert!(fa.z.abs() >= 0.5 + 0.3 && fb.z.abs() >= 0.5 + 0.3, "out of the blocker: {fa} {fb}");
        let apart = Vec2::new(fa.x - fb.x, fa.z - fb.z).length();
        assert!(apart >= PLAYER_SPACING_M - 1e-3, "not inside each other: {fa} {fb} ({apart:.2} m)");
        assert!(fa.distance(Vec3::new(0.0, 0.0, 0.2)) <= CLEAR_SEARCH_RADIUS_M && fb.distance(Vec3::new(0.4, 0.0, 0.3)) <= CLEAR_SEARCH_RADIUS_M);
        assert!(feet_of(w, open).distance(Vec3::new(5.3, 0.0, 6.7)) < 0.02, "open floor: exactly as asked, {}", feet_of(w, open));
        assert!(feet_of(w, beside).distance(bystander + Vec3::X) < 0.02, "1 m from someone is free: {}", feet_of(w, beside));
    }

    /// The same with the arrival pass on (the server's default): both are held at their new landings as new jumps,
    /// and those landings are apart too (the second sees the spot the first claimed this frame).
    #[test]
    fn retargeted_landings_of_two_tps_are_apart() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = placement_app(true, false);
        let w = app.world_mut();
        let start = Vec3::new(10.0, 0.0, 10.0);
        let a = tp_player(w, Vec3::new(0.0, 0.0, 0.2), start, 1);
        let b = tp_player(w, Vec3::new(0.4, 0.0, 0.3), start, 2);
        w.run_system_once(release_held).expect("release_held");
        let (ha, hb) = (w.get::<TpHold>(a).expect("held at its landing").feet, w.get::<TpHold>(b).expect("held at its landing").feet);
        assert!(Vec2::new(ha.x - hb.x, ha.z - hb.z).length() >= PLAYER_SPACING_M - 1e-3, "{ha} {hb}");
    }

    /// Trailer shoot: a `/tp` into a seam of the street collision (no surface in the column, ground all around) was
    /// held 20 s and sent back to its start without a word. It lands on the nearest standable spot now.
    #[test]
    fn tp_into_a_collision_seam_lands_beside_it() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = placement_app(false, true);
        let w = app.world_mut();
        let start = Vec3::new(10.0, 0.0, 10.0);
        let p = tp_player(w, Vec3::new(0.0, 1.0, 0.0), start, 1);
        w.run_system_once(release_held).expect("release_held");
        let f = feet_of(app.world(), p);
        assert!(app.world().get::<TpHold>(p).is_none(), "released");
        assert!(f.y.abs() < 0.05 && f.x.abs() >= 0.1 && f.distance(Vec3::ZERO) <= 1.0, "on the street beside the seam, not back at the start: {f}");
    }

    /// A `/tp` with no ground within reach still goes back to its start, and now says so.
    #[test]
    fn tp_with_no_ground_returns_and_says_why() {
        use bevy::ecs::system::RunSystemOnce;
        let mut app = placement_app(false, true);
        let w = app.world_mut();
        let start = Vec3::new(10.0, 0.0, 10.0);
        // Far out over the void beside the floor (which ends at x = 20).
        let p = tp_player(w, Vec3::new(40.0, 0.0, 0.0), start, 1);
        w.entity_mut(p).insert(TpHold { feet: Vec3::new(40.0, 0.0, 0.0), since: -GROUND_TIMEOUT_S - 1.0 });
        w.run_system_once(release_held).expect("release_held");
        assert!(feet_of(app.world(), p).distance(start) < 0.05, "back at the start");
        let asked = Vec3::new(40.0, 0.0, 0.0);
        let text = TpOutcome::NoGround { asked, back: Some(start) }.notice(true).expect("a failure is always told");
        assert!(text.contains("(40.0, 0.0, 0.0)") && text.contains("no ground within 4 m") && text.contains("returned"), "{text}");
        assert_eq!(TpOutcome::Landed { at: asked }.notice(false), None, "a Floo / respawn landing says nothing");
        assert_eq!(TpOutcome::Landed { at: asked }.notice(true).as_deref(), Some("Teleported to (40.0, 0.0, 0.0)."));
        assert!(TpOutcome::Blocked { at: asked }.notice(false).is_some_and(|t| t.contains("/stuck")));
    }

    #[test]
    fn taken_spots_are_other_players_only() {
        let (me, other) = (Entity::from_bits(1 << 32 | 1), Entity::from_bits(1 << 32 | 2));
        let mut t = Taken::default();
        t.claim(other, Vec3::ZERO);
        t.claim(me, Vec3::new(5.0, 0.0, 0.0));
        assert!(t.by_other(me, Vec3::new(0.5, 0.0, 0.0)), "inside the other's capsule");
        assert!(!t.by_other(me, Vec3::new(0.9, 0.0, 0.0)), "beside it");
        assert!(!t.by_other(me, Vec3::new(0.0, 3.0, 0.0)), "a storey up");
        assert!(!t.by_other(me, Vec3::new(5.0, 0.0, 0.0)), "its own spot");
        t.claim(other, Vec3::new(9.0, 0.0, 0.0));
        assert!(!t.by_other(me, Vec3::ZERO), "a claim moves the spot");
    }

    /// M03: a release keeps `Transit` marked changed for `RELEASE_ECHO_S` (fresh replication
    /// mutations), then stops.
    #[test]
    fn release_is_echoed_then_stops() {
        let mut app = app();
        app.add_systems(Update, echo_release.after(sync_transit));
        let p = app.world_mut().spawn(TpHold { feet: Vec3::new(1.0, 0.0, 1.0), since: 0.0 }).id();
        app.update();
        assert!(app.world().get::<Transit>(p).is_some_and(|t| t.active));
        app.world_mut().entity_mut(p).remove::<TpHold>();
        app.update();
        assert!(app.world().get::<Transit>(p).is_some_and(|t| !t.active));
        assert!(app.world().get::<ReleaseEcho>(p).is_some(), "the release is echoed");
        let before = app.world_mut().change_tick();
        app.update();
        let now = app.world_mut().change_tick();
        let last = app.world().entity(p).get_ref::<Transit>().expect("transit").last_changed();
        assert!(last.is_newer_than(before, now), "still marked changed while echoing");
        app.world_mut().entity_mut(p).insert(ReleaseEcho { until: -1.0 });
        app.update();
        app.update();
        assert!(app.world().get::<ReleaseEcho>(p).is_none(), "the echo ends");
    }

    /// A held jump re-sends its start every frame (a lost start pinned a body for 15 s).
    #[test]
    fn active_jump_is_echoed() {
        let mut app = app();
        app.add_systems(Update, echo_active.after(sync_transit));
        let p = app.world_mut().spawn(TpHold { feet: Vec3::new(1.0, 0.0, 1.0), since: 0.0 }).id();
        app.update();
        let before = app.world_mut().change_tick();
        app.update();
        let now = app.world_mut().change_tick();
        let t = app.world().entity(p).get_ref::<Transit>().expect("transit");
        assert!(t.active && t.last_changed().is_newer_than(before, now), "re-marked while active");
    }

    /// A Floo jump is one transition: the departure (pinned at the fireplace, focus at the
    /// destination) and its `TpHold` tail share a seq; a later `/tp` is the next one.
    #[test]
    fn floo_departure_and_tail_share_a_seq() {
        let mut app = app();
        let (origin, target) = (Vec3::new(1.0, 0.0, 2.0), Vec3::new(300.0, -3.0, -690.0));
        let p = app.world_mut().spawn(crate::floo::FlooHold { origin, target, target_yaw: 0.0, since: 0.0, cost: 0 }).id();
        app.update();
        let t = *app.world().get::<Transit>(p).expect("transit");
        assert!(t.active && !t.arrived && t.seq == 1 && t.kind == TransitKind::Floo);
        assert_eq!((t.pin, t.dest), (origin, target));
        // The departure streams the destination's collision.
        let focus = app.world().get::<DestFocus>(p).expect("dest focus").0;
        app.update();
        assert_eq!(app.world().get::<Transform>(focus).map(|tf| tf.translation), Some(target));

        // Arrival: the Floo hold hands over to a plain TpHold at the target.
        app.world_mut().entity_mut(p).remove::<crate::floo::FlooHold>().insert(TpHold { feet: target, since: 1.0 });
        app.update();
        let t = *app.world().get::<Transit>(p).expect("transit");
        assert!(t.active && t.arrived && t.seq == 1 && t.kind == TransitKind::Floo && t.pin == target);
        assert!(app.world().get::<DestFocus>(p).is_none(), "the body itself is at the destination now");

        // Released, then a console /tp: a new transition.
        app.world_mut().entity_mut(p).remove::<TpHold>();
        app.update();
        assert!(!app.world().get::<Transit>(p).expect("transit").active);
        app.world_mut().entity_mut(p).insert((TpHold { feet: Vec3::ZERO, since: 2.0 }, TransitKindTag(TransitKind::Respawn)));
        app.update();
        let t = *app.world().get::<Transit>(p).expect("transit");
        assert!(t.active && t.seq == 2 && t.kind == TransitKind::Respawn);
    }

    /// Collision dungeon-1 (the Cairn vault hallway, HN_AU): a body walking off a floor's end is
    /// grounded by its capsule's rim for a moment with its centre already over the void. Only a
    /// spot `footing` accepts becomes the safe footing, and a rescue's candidates are re-checked.
    #[test]
    fn footing_must_check_out_before_it_is_safe() {
        let mut g = FallGuard::default();
        let dt = 1.0 / 60.0;
        // The hallway floor ends at x = 35.5; the walk goes on to x = 36.3 (grounded throughout,
        // as the capsule's rim keeps it), then falls.
        let edge = 35.5;
        let mut footing = |p: Vec3| p.x <= edge - 0.3;
        for i in 0..300 {
            let x = 30.0 + i as f32 * 0.02;
            let at = Vec3::new(x, -42.0, -1007.4);
            assert_eq!(g.step_checked(i as f32 * dt, dt, at, walk(true, 0.0), None, &mut footing), FallVerdict::Fine);
        }
        let safe = g.safe.expect("a footing on the floor");
        assert!(safe.x <= edge - 0.3, "the footing is on the floor, not on its lip: {safe}");
        // The unchecked guard (the pre-dungeon-1 behaviour) takes the lip.
        let mut old = FallGuard::default();
        for i in 0..300 {
            let at = Vec3::new(30.0 + i as f32 * 0.02, -42.0, -1007.4);
            old.step(i as f32 * dt, dt, at, walk(true, 0.0), None);
        }
        assert!(old.safe.is_some_and(|s| s.x > edge), "unchecked: the last grounded spot, past the edge");
        // Re-checked at rescue time: a footing that lost its floor is passed over for the one
        // before it; none holding is `None` (the caller then searches around it).
        let fell = Vec3::new(39.4, -51.4, -1007.6);
        let mut two = FallGuard { safe: Some(Vec3::new(33.0, -42.0, -1007.4)), prev_safe: Some(Vec3::new(30.0, -42.0, -1007.4)), ..default() };
        assert_eq!(two.rescue_target_checked(fell, &mut |p| p.x < 31.0), two.prev_safe);
        assert_eq!(two.rescue_target_checked(fell, &mut |_| false), None);
        assert_eq!(two.rescue_target_checked(fell, &mut |_| true), two.safe);
        two.safe = None;
        assert_eq!(two.rescue_target_checked(fell, &mut |_| true), two.prev_safe);
    }

    /// Collision dungeon-1 on real colliders: a floor that ends at x = 0 (the void beyond), a low
    /// ceiling over part of it. Footing needs the floor under the centre and the whole footprint,
    /// and room for the capsule; a rescue pin over the void finds the nearest real footing.
    #[test]
    fn footing_ok_rejects_a_lip_and_no_headroom() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        // Floor: x -20..0, top at y 0.
        w.spawn((RigidBody::Static, Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(-10.0, -0.5, 0.0)));
        // A 1.0 m high crawlspace ceiling over x -20..-15.
        w.spawn((RigidBody::Static, Collider::cuboid(5.0, 1.0, 20.0), Transform::from_xyz(-17.5, 1.5, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let ok = |app: &mut App, p: Vec3| app.world_mut().run_system_once(move |s: SpatialQuery| footing_ok(&s, &SpatialQueryFilter::default(), &|_| false, p)).expect("spatial");
        assert!(ok(&mut app, Vec3::new(-5.0, 0.0, 0.0)), "open floor");
        assert!(!ok(&mut app, Vec3::new(0.3, 0.0, 0.0)), "centre over the void (the capsule's rim on the lip)");
        assert!(!ok(&mut app, Vec3::new(-0.1, 0.0, 0.0)), "the footprint hangs over the edge");
        assert!(!ok(&mut app, Vec3::new(-17.0, 0.0, 0.0)), "no headroom under the ceiling");
        assert!(!ok(&mut app, Vec3::new(5.0, 0.0, 0.0)), "the void");
        let near = app
            .world_mut()
            .run_system_once(|s: SpatialQuery| nearest_footing(&s, &SpatialQueryFilter::default(), &|_| false, Vec3::new(0.3, 0.0, 0.0), &|_| false))
            .expect("spatial");
        match near {
            Placement::Moved { feet, .. } => {
                assert!(feet.x <= -0.25 && feet.y.abs() < 0.05, "back on the floor: {feet}");
                assert!(ok(&mut app, feet), "and a real footing");
            }
            other => panic!("expected a footing on the floor, got {other:?}"),
        }
        assert_eq!(
            app.world_mut().run_system_once(|s: SpatialQuery| nearest_footing(&s, &SpatialQueryFilter::default(), &|_| false, Vec3::new(-5.0, 0.0, 0.0), &|_| false)).expect("spatial"),
            Placement::Clear
        );
    }

    /// Collision dungeon-1: a rescue hold whose pin has no floor (the collision changed since) is
    /// released on the nearest real footing, never on the "first surface above" probe (the
    /// hillside 28 m over the Cairn vault hallway); a `/tp` keeps that probe (a target under the
    /// ground lands on top of it).
    #[test]
    fn rescue_release_never_climbs_the_mountain() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        let w = app.world_mut();
        // The hallway floor (x -20..0, top y 0) and the hillside 28 m over the void beyond it.
        w.spawn((RigidBody::Static, Collider::cuboid(20.0, 1.0, 20.0), Transform::from_xyz(-10.0, -0.5, 0.0)));
        w.spawn((RigidBody::Static, Collider::cuboid(40.0, 2.0, 40.0), Transform::from_xyz(10.0, 27.0, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let start = |w: &mut World, feet: Vec3, kind: TransitKind| {
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            w.spawn((TpHold { feet, since: -10.0 }, TransitKindTag(kind), Position(body), Transform::from_translation(body), LinearVelocity::ZERO)).id()
        };
        let pin = Vec3::new(0.5, 0.0, 0.0);
        let rescue = start(app.world_mut(), pin, TransitKind::Rescue);
        let tp = start(app.world_mut(), pin + Vec3::Z * 10.0, TransitKind::Teleport);
        // A dungeon arrival / `/tp` asked onto the floor's lip (half its footprint over the void).
        let lip = start(app.world_mut(), Vec3::new(-0.1, 0.0, -5.0), TransitKind::Dungeon);
        app.world_mut().run_system_once(release_held).expect("release_held");
        app.update();
        let feet = |w: &World, e: Entity| w.get::<Position>(e).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let r = feet(app.world(), rescue);
        assert!(app.world().get::<TpHold>(rescue).is_none(), "released");
        assert!(r.y.abs() < 0.05 && r.x <= -0.25 && r.distance(pin) <= CLEAR_SEARCH_RADIUS_M + 0.01, "the rescue lands on the hallway floor: {r}");
        let t = feet(app.world(), tp);
        assert!((t.y - 28.0).abs() < 0.05, "a /tp under the hillside still lands on top of it: {t}");
        let l = feet(app.world(), lip);
        assert!(l.y.abs() < 0.05 && l.x <= -0.25, "a landing on the lip moves onto the floor: {l}");
    }
    /// Arrival pass: a player's `/tp` into the air over a floor 24 m down (the Grand Staircase
    /// well) is first held at the landing as a new jump (new seq, pin = landing), and released there
    /// only once the owner answers that jump: both sides release from the same pin. A landing on
    /// the pin itself keeps its jump. NPC travellers (no owner) release as before.
    #[test]
    fn far_landing_is_held_there_as_a_new_jump() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(80.0, 1.0, 80.0), Transform::from_xyz(0.0, -24.5, 0.0)));
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(10.0, 1.0, 10.0), Transform::from_xyz(30.0, -0.5, 30.0)));
        for _ in 0..4 {
            app.update();
        }
        let player = |w: &mut World, feet: Vec3, seq: u32| {
            let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
            let t = Transit { seq, active: true, kind: TransitKind::Teleport, pin: feet, dest: feet, arrived: true };
            w.spawn((
                ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(seq as u64), placed: true, spawned_at: 0.0, cell: None },
                TpHold { feet, since: -10.0 },
                t,
                ClientAck(seq),
                Position(body),
                Transform::from_translation(body),
                LinearVelocity::ZERO,
            ))
            .id()
        };
        let air = player(app.world_mut(), Vec3::new(0.0, 0.0, 0.0), 5);
        let floor = player(app.world_mut(), Vec3::new(30.0, 0.0, 30.0), 9);
        let npc = app.world_mut().spawn((TpHold { feet: Vec3::new(-5.0, 0.0, 0.0), since: -10.0 }, Position(Vec3::new(-5.0, 1.0, 0.0)), Transform::default(), LinearVelocity::ZERO)).id();
        let w = app.world_mut();
        w.run_system_once(release_held).expect("release_held");
        w.run_system_once(sync_transit).expect("sync_transit");
        let hold = w.get::<TpHold>(air).expect("still held, at the landing");
        assert!((hold.feet - Vec3::new(0.0, -24.0, 0.0)).length() < 0.05, "pinned at the landing: {}", hold.feet);
        let t = *w.get::<Transit>(air).unwrap();
        assert!(t.active && t.seq == 6 && (t.pin - hold.feet).length() < 1e-4 && t.kind == TransitKind::Teleport, "a new jump to the landing: {t:?}");
        assert!(w.get::<TpHold>(floor).is_none(), "a landing on the pin releases as before");
        assert_eq!(w.get::<Transit>(floor).unwrap().seq, 9, "and keeps its jump");
        assert!(w.get::<TpHold>(npc).is_none(), "an NPC traveller releases as before");
        // The old ready (seq 5) does not release it; the answer for the landing does.
        w.run_system_once(release_held).expect("release_held");
        w.run_system_once(sync_transit).expect("sync_transit");
        assert!(w.get::<TpHold>(air).is_some(), "waits for the owner's answer to the new jump");
        assert_eq!(w.get::<Transit>(air).unwrap().seq, 6, "no second bump");
        w.entity_mut(air).insert(ClientAck(6));
        w.run_system_once(release_held).expect("release_held");
        let feet = w.get::<Position>(air).unwrap().0 - Vec3::Y * (FLOAT_HEIGHT + 0.05);
        assert!(w.get::<TpHold>(air).is_none() && (feet - Vec3::new(0.0, -24.0, 0.0)).length() < 0.05, "released at its pin: {feet}");
        assert!(w.get::<ArrivalRetargeted>(air).is_none(), "the marker goes with the hold");
    }

    /// RC60 gate: a fresh untagged hold (`/tpnpc`) retargeted before `sync_transit` ran must not
    /// inherit the previous jump's kind (a Room of Requirement exit's Dungeon): that sent the owner a
    /// Dungeon jump inside the world it was in, and its later jumps waited for "world" forever.
    #[test]
    fn retarget_of_a_new_hold_is_a_teleport_not_the_previous_jumps_kind() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(80.0, 1.0, 80.0), Transform::from_xyz(0.0, -24.5, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        // The previous jump (a Room exit, released) went elsewhere; the new hold has no kind tag.
        let old_dest = Vec3::new(-57.0, 29.0, -147.0);
        let feet = Vec3::ZERO;
        let body = feet + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let p = app
            .world_mut()
            .spawn((
                ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(4), placed: true, spawned_at: 0.0, cell: None },
                TpHold { feet, since: -10.0 },
                Transit { seq: 4, active: false, kind: TransitKind::Dungeon, pin: old_dest, dest: old_dest, arrived: true },
                ClientAck(4),
                Position(body),
                Transform::from_translation(body),
                LinearVelocity::ZERO,
            ))
            .id();
        let w = app.world_mut();
        w.run_system_once(release_held).expect("release_held");
        w.run_system_once(sync_transit).expect("sync_transit");
        let t = *w.get::<Transit>(p).unwrap();
        assert!(t.active && t.kind == TransitKind::Teleport, "the retargeted new jump is a Teleport: {t:?}");
    }

    /// Transit hardening: a fresh jump on a plain hold that carries a `Dungeon` kind (no
    /// `DungeonHold`, no active Dungeon jump to continue) is a move inside one world: it goes out as
    /// a Teleport. `KindCheck(false)` (= `OPENHL_TRANSIT_KIND_CHECK=0`) reproduces the RC60 send: a
    /// Dungeon jump into the world the client is already in.
    #[test]
    fn dungeon_kind_without_a_world_change_is_sent_as_a_teleport() {
        let run = |check: bool| {
            let mut app = app();
            app.insert_resource(KindCheck(check));
            let old = Vec3::new(-57.0, 29.0, -147.0);
            let p = app
                .world_mut()
                .spawn((
                    TpHold { feet: Vec3::new(-34.4, 1.0, -154.2), since: 0.0 },
                    TransitKindTag(TransitKind::Dungeon),
                    Transit { seq: 4, active: false, kind: TransitKind::Dungeon, pin: old, dest: old, arrived: true },
                    shared::net::PlayerWorld::Overland,
                ))
                .id();
            app.update();
            *app.world().get::<Transit>(p).unwrap()
        };
        let on = run(true);
        assert!(on.active && on.seq == 5 && on.kind == TransitKind::Teleport, "checked: {on:?}");
        let off = run(false);
        assert!(off.active && off.seq == 5 && off.kind == TransitKind::Dungeon, "unchecked (the RC60 hang's send): {off:?}");
    }

    /// The kinds a real trip sends are left alone: a dungeon / Floo hold's own kind, the tail or
    /// arrival retarget of an active jump of that kind, and every server kind.
    #[test]
    fn checked_kind_keeps_real_trips() {
        let idle = Transit::default();
        let active = |kind| Transit { seq: 3, active: true, kind, ..default() };
        assert_eq!(checked_kind(TransitKind::Dungeon, false, true, &idle), TransitKind::Dungeon);
        assert_eq!(checked_kind(TransitKind::Floo, true, false, &idle), TransitKind::Floo);
        assert_eq!(checked_kind(TransitKind::Dungeon, false, false, &active(TransitKind::Dungeon)), TransitKind::Dungeon, "a dungeon arrival's retarget");
        assert_eq!(checked_kind(TransitKind::Floo, false, false, &active(TransitKind::Floo)), TransitKind::Floo, "a Floo arrival's retarget");
        for k in [TransitKind::Teleport, TransitKind::Respawn, TransitKind::Curfew, TransitKind::Rescue] {
            assert_eq!(checked_kind(k, false, false, &idle), k);
        }
        assert_eq!(checked_kind(TransitKind::Dungeon, false, false, &idle), TransitKind::Teleport);
        assert_eq!(checked_kind(TransitKind::Dungeon, false, false, &active(TransitKind::Teleport)), TransitKind::Teleport);
        assert_eq!(checked_kind(TransitKind::Floo, false, false, &Transit { active: false, ..active(TransitKind::Floo) }), TransitKind::Teleport, "a stale Floo kind");
    }

    /// RC61 follow-ups: a superseded jump warns only when it was stuck on its client.
    #[test]
    fn superseded_jumps_warn_only_when_stuck() {
        // A dungeon arrival retarget (no ground wait on the TpHold side yet) and a quick second `/tp`.
        assert!(!superseded_stuck(false, None, true));
        assert!(!superseded_stuck(false, Some(0.4), true));
        assert!(!superseded_stuck(false, Some(ACK_STUCK_LOG_S - 1.0), true));
        // Genuinely stuck: the ground was ready and the client said nothing for 30 s.
        assert!(superseded_stuck(false, Some(ACK_STUCK_LOG_S + 5.0), true));
        // Answered: never.
        assert!(!superseded_stuck(true, Some(500.0), true));
        // `OPENHL_TRANSIT_SUPERSEDE_STRICT=0`: every unanswered one (RC61).
        assert!(superseded_stuck(false, None, false));
    }

    /// Transit hardening: a `/tp` whose client never answers does not hold up the curfew escort
    /// begun meanwhile (a new jump at once, with its own seq and kind, released on its own answer),
    /// and a hold nobody answers still ends at `ACK_TIMEOUT_S`. `release_held` and `sync_transit`
    /// initialise and run in a World with physics.
    #[test]
    fn unanswered_hold_is_superseded_by_the_escort_and_times_out() {
        use std::time::Duration;

        use bevy::{ecs::system::RunSystemOnce, time::TimeUpdateStrategy};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default(), bevy::transform::TransformPlugin, PhysicsPlugins::default()))
            .insert_resource(TransitConfig { enabled: true })
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / 60.0)));
        app.init_asset::<Mesh>();
        app.finish();
        app.cleanup();
        // A floor whose top is y = 0 everywhere the test lands.
        app.world_mut().spawn((RigidBody::Static, Collider::cuboid(200.0, 1.0, 200.0), Transform::from_xyz(0.0, -0.5, 0.0)));
        for _ in 0..4 {
            app.update();
        }
        let tp = Vec3::new(10.0, 0.0, 10.0);
        let body = tp + Vec3::Y * (FLOAT_HEIGHT + 0.05);
        let player = || (ServerPlayer { link: Entity::PLACEHOLDER, peer: lightyear::prelude::PeerId::Netcode(5), placed: true, spawned_at: 0.0, cell: None }, Position(body), Transform::from_translation(body), LinearVelocity::ZERO);
        let p = app.world_mut().spawn((player(), TpHold { feet: tp, since: 0.0 }, TransitFrom(Vec3::ZERO))).id();
        let step = |app: &mut App| {
            let w = app.world_mut();
            // (The fixed tick's pin: held bodies stand at their hold.)
            w.run_system_once(pin_held).expect("pin_held");
            w.run_system_once(release_held).expect("release_held");
            w.run_system_once(sync_transit).expect("sync_transit");
        };
        step(&mut app);
        step(&mut app);
        let t = *app.world().get::<Transit>(p).unwrap();
        assert!(t.active && t.kind == TransitKind::Teleport, "the /tp is held for its client: {t:?}");
        assert!(app.world().get::<TpHold>(p).is_some(), "no answer yet: still held");
        // The escort begins over it: a new jump at once (not queued behind the unanswered one).
        let room = Vec3::new(-20.0, 0.0, 30.0);
        {
            let mut commands = app.world_mut().commands();
            begin(&mut commands, p, room, TransitKind::Curfew, 0.0);
        }
        app.world_mut().flush();
        step(&mut app);
        let e = *app.world().get::<Transit>(p).unwrap();
        assert!(e.active && e.seq == t.seq + 1 && e.kind == TransitKind::Curfew && e.dest == room, "the escort is its own jump: {e:?}");
        // Its client answers the escort (not the stale /tp): released at the common room.
        app.world_mut().entity_mut(p).insert(ClientAck(e.seq));
        step(&mut app);
        assert!(app.world().get::<TpHold>(p).is_none(), "the escort released on its own answer");
        let pos = app.world().get::<Position>(p).unwrap().0;
        assert!(Vec2::new(pos.x - room.x, pos.z - room.z).length() < 0.6, "at the common room: {pos}");
        // A hold nobody ever answers ends at ACK_TIMEOUT_S.
        let q = app.world_mut().spawn((player(), TpHold { feet: tp, since: 0.0 })).id();
        step(&mut app);
        step(&mut app);
        assert!(app.world().get::<TpHold>(q).is_some());
        app.world_mut().get_mut::<TpHold>(q).unwrap().since = -(ACK_TIMEOUT_S + 1.0);
        step(&mut app);
        assert!(app.world().get::<TpHold>(q).is_none(), "released at the ack timeout");
    }

    /// rc96: the first `/stuck` goes to the footing; asked again within the window while still where
    /// it left you, a safe anchor (the footing's cooldown does not apply); moved on, or the window
    /// gone, the ordinary rule again.
    #[test]
    fn stuck_escalates_only_when_the_footing_failed() {
        let (window, near, cd, anchor_cd) = (STUCK_ANCHOR_WINDOW_S.get(), STUCK_ANCHOR_NEAR_M.get(), STUCK_COOLDOWN_S.get(), STUCK_ANCHOR_COOLDOWN_S.get());
        assert!(window > 0.0 && window < cd, "the defaults this test reads: window {window} s under the cooldown {cd} s");
        let put = Vec3::new(10.0, 2.0, -5.0);
        let first = StuckAsk { now: 100.0, feet: put + Vec3::X * 3.0, ..Default::default() };
        assert_eq!(stuck_plan(&first), Ok(StuckPlan::Footing));
        let again = |dt: f32, feet: Vec3| StuckAsk { now: 100.0 + dt, feet, last: Some(100.0), last_to: Some(put), ..Default::default() };
        // Still where it left them, inside the window: the footing did not help.
        assert_eq!(stuck_plan(&again(10.0, put)), Ok(StuckPlan::Anchor));
        assert_eq!(stuck_plan(&again(window, put + Vec3::Z * (near - 0.1))), Ok(StuckPlan::Anchor));
        // Walked off (the footing worked): the ordinary cooldown.
        let walked = stuck_plan(&again(10.0, put + Vec3::Z * (near + 1.0)));
        assert!(walked.as_ref().is_err_and(|e| e.starts_with("You can use /stuck again in")), "{walked:?}");
        // Past the window: the ordinary cooldown, then the footing again (and the window restarts).
        assert!(stuck_plan(&again(window + 1.0, put)).is_err());
        assert_eq!(stuck_plan(&again(cd + 1.0, put)), Ok(StuckPlan::Footing));
        // The anchor's own cooldown.
        let recent = StuckAsk { last_anchor: Some(100.0 - (anchor_cd - 200.0)), ..again(10.0, put) };
        assert_eq!(stuck_plan(&recent), Err("Still stuck? /stuck can take you to safety in 190 s.".into()));
        let old = StuckAsk { last_anchor: Some(100.0 - anchor_cd), ..again(10.0, put) };
        assert_eq!(stuck_plan(&old), Ok(StuckPlan::Anchor));
    }

    /// rc96: refusals. Travelling, curfew and a fight refuse every `/stuck`; a curse and a duel
    /// refuse only the anchor (the fast-travel form).
    #[test]
    fn stuck_refusals() {
        let put = Vec3::new(1.0, 0.0, 1.0);
        let first = StuckAsk { now: 50.0, feet: put, ..Default::default() };
        let anchor = StuckAsk { last: Some(45.0), last_to: Some(put), ..first };
        assert_eq!(stuck_plan(&anchor), Ok(StuckPlan::Anchor));
        for (a, why) in [
            (StuckAsk { held: true, ..anchor }, "You are already on your way."),
            (StuckAsk { curfew: true, ..anchor }, "Not while you are caught out after curfew or in detention."),
            (StuckAsk { in_combat: true, ..anchor }, "Not in the middle of a fight."),
            (StuckAsk { in_combat: true, ..first }, "Not in the middle of a fight."),
            (StuckAsk { cursed: true, ..anchor }, "Not while you are cursed."),
            (StuckAsk { duel: true, ..anchor }, "Not during a duel."),
        ] {
            assert_eq!(stuck_plan(&a), Err(why.into()), "{a:?}");
        }
        assert_eq!(stuck_plan(&StuckAsk { cursed: true, duel: true, ..first }), Ok(StuckPlan::Footing));
        assert!(anchor_refusal(&StuckAsk { cursed: true, ..first }).is_some());
        assert!(anchor_refusal(&first).is_none());
    }

    /// rc96: the anchor is the player's own common-room flame, else the nearest always-loaded
    /// anchor, else the spawn; a dungeon keeps its arrival spot.
    #[test]
    fn safe_anchor_prefers_home_then_the_nearest_warm_point() {
        use shared::{appearance::House, net::PlayerWorld};
        let raven = Vec3::new(300.0, 40.0, 10.0);
        let floo = [flame("FT_HW_GreatHall", Vec3::new(5.0, 0.0, 5.0)), flame(crate::floo::common_room_of(House::Ravenclaw), raven)];
        let spawn = Vec3::new(-50.0, 0.0, 0.0);
        let warm = [("spawn".to_owned(), spawn), ("RavenclawCommonRoom".to_owned(), raven)];
        let near = Vec3::new(-40.0, 0.0, 0.0);
        let ov = PlayerWorld::Overland;
        assert_eq!(safe_anchor(Some(&ov), None, Some(House::Ravenclaw), &floo, &warm, Some(spawn), near), raven);
        // No flame for that house loaded: the nearest warm point.
        assert_eq!(safe_anchor(Some(&ov), None, Some(House::Hufflepuff), &floo, &warm, Some(spawn), near), spawn);
        assert_eq!(safe_anchor(None, None, None, &floo, &warm, Some(spawn), raven + Vec3::X), raven);
        assert_eq!(safe_anchor(None, None, None, &[], &[], Some(spawn), near), spawn);
        assert_eq!(safe_anchor(Some(&PlayerWorld::Dungeon("Cairn_Dungeon_13".into())), None, Some(House::Ravenclaw), &floo, &warm, Some(spawn), near), Vec3::ZERO);
    }

    /// rc150: `/stuck` in a dungeon (its footing fallback and its safe anchor) goes to the dungeon's arrival spot, the
    /// rule the rc149 fall rescue uses, not the world's raw origin; the Overland is unchanged.
    #[test]
    fn stuck_in_a_dungeon_goes_to_its_arrival() {
        use shared::{appearance::House, net::PlayerWorld};
        let arrival = Vec3::new(3.0, 19.3, 1.0);
        let inst = crate::dungeons::DungeonInstances::with_arrival("Cairn_Dungeon_13", arrival);
        let dg = PlayerWorld::Dungeon("Cairn_Dungeon_13".into());
        let spawn = Some(Vec3::new(-50.0, 0.0, 0.0));
        let raven = Vec3::new(300.0, 40.0, 10.0);
        let floo = [flame(crate::floo::common_room_of(House::Ravenclaw), raven)];
        assert_eq!(safe_anchor(Some(&dg), Some(&inst), Some(House::Ravenclaw), &floo, &[], spawn, Vec3::ZERO), arrival);
        assert_eq!(world_fallback(Some(&dg), Some(&inst), spawn, &floo, Vec3::ZERO, &|_| true), arrival);
        assert_eq!(safe_anchor(Some(&PlayerWorld::Overland), Some(&inst), Some(House::Ravenclaw), &floo, &[], spawn, Vec3::ZERO), raven);
        assert_eq!(safe_anchor(Some(&PlayerWorld::Dungeon("Unbuilt".into())), Some(&inst), None, &floo, &[], spawn, Vec3::ZERO), Vec3::ZERO, "unbuilt: the origin");
    }

    /// A floor with a sealed 3 x 3 m pocket of walls (inside x, z in -1.5..1.5) and open floor
    /// beyond it, the `/stuck` system, and a Ravenclaw common-room flame at `home`.
    fn stuck_app(home: Vec3) -> App {
        let mut bodies = vec![(Collider::cuboid(60.0, 1.0, 60.0), Vec3::new(0.0, -0.5, 0.0))];
        for (size, at) in [
            (Vec3::new(4.0, 4.0, 0.5), Vec3::new(0.0, 2.0, -1.75)),
            (Vec3::new(4.0, 4.0, 0.5), Vec3::new(0.0, 2.0, 1.75)),
            (Vec3::new(0.5, 4.0, 4.0), Vec3::new(-1.75, 2.0, 0.0)),
            (Vec3::new(0.5, 4.0, 4.0), Vec3::new(1.75, 2.0, 0.0)),
        ] {
            bodies.push((Collider::cuboid(size.x, size.y, size.z), at));
        }
        let mut app = fall_app(&bodies);
        app.add_systems(Update, stuck_requests.after(fall_guard));
        app.insert_resource(crate::floo::FlooPoints(vec![flame(crate::floo::common_room_of(shared::appearance::House::Ravenclaw), home)]));
        for _ in 0..3 {
            app.update();
        }
        app
    }

    /// rc96, `stuck_requests` itself in a World: the dead-end pocket a traversal sweep found
    /// (enclosed floor, no exit) is caught at the first `/stuck`; an ordinary footing that did not
    /// help is escalated by the second. Both go through the ordinary hold (a `TpHold`, a Rescue).
    /// Also the initialise-in-World check: `stuck_requests` runs beside physics and `fall_guard`
    /// (one test only: the request queue is process-wide).
    #[test]
    fn stuck_gets_a_player_out_of_a_sealed_pocket() {
        use bevy::ecs::system::RunSystemOnce;
        let home = Vec3::new(20.0, 0.0, 20.0);
        let mut app = stuck_app(home);
        app.world_mut().run_system_once(stuck_requests).expect("stuck_requests params valid");
        let raven = shared::appearance::Appearance { house: shared::appearance::House::Ravenclaw, ..Default::default() };
        let spawn_in = |app: &mut App, feet: Vec3, safe: Vec3| {
            let link = app.world_mut().spawn_empty().id();
            let e = player_at(app, feet);
            app.world_mut().entity_mut(e).insert((PlayerName("Stuck".into()), raven.clone()));
            app.world_mut().get_mut::<ServerPlayer>(e).unwrap().link = link;
            // One frame first: the guard adopts this world (a footing never carries across worlds).
            app.update();
            app.world_mut().get_mut::<FallGuard>(e).unwrap().safe = Some(safe);
            (e, link)
        };
        let held_at = |app: &App, e: Entity| app.world().get::<TpHold>(e).map(|h| h.feet);
        let ask = |app: &mut App, link: Entity| {
            assert!(intercept_stuck(link, " /STUCK "));
            app.update();
        };
        // The fill itself: the pocket is enclosed, open floor is not.
        let (pocket, open) = (Vec3::new(0.3, 0.0, 0.2), Vec3::new(10.0, 0.0, -8.0));
        let fills = app
            .world_mut()
            .run_system_once(move |spatial: SpatialQuery| {
                let f = SpatialQueryFilter::default();
                (is_pocket(&spatial, &f, pocket, 8.0, |_| true), is_pocket(&spatial, &f, open, 8.0, |_| true), is_pocket(&spatial, &f, pocket, 0.0, |_| true))
            })
            .expect("fill runs");
        assert_eq!(fills, (true, false, false), "(pocket, open floor, check off)");

        // 1. In the pocket, its floor the footing (stood on it 0.5 s): out at the first /stuck.
        let (a, link_a) = spawn_in(&mut app, Vec3::new(-0.8, 0.0, 0.0), pocket);
        ask(&mut app, link_a);
        assert_eq!(held_at(&app, a), Some(home), "a pocket footing goes to the common room at once");
        assert_eq!(app.world().get::<TransitKindTag>(a).map(|k| k.0), Some(TransitKind::Rescue));
        let g = app.world().get::<FallGuard>(a).unwrap();
        assert!(g.last_anchor.is_some() && g.stuck_to == Some(home), "{g:?}");

        // 2. On open floor whose footing "does not help" (the player is still there): footing, then the anchor.
        let (b, link_b) = spawn_in(&mut app, open + Vec3::X * 2.0, open);
        ask(&mut app, link_b);
        assert_eq!(held_at(&app, b), Some(open), "first /stuck: the last safe footing");
        // The hold ends (released on the footing), the player still there; asks again.
        app.world_mut().entity_mut(b).remove::<(TpHold, TransitKindTag, TransitFrom)>();
        let body = open + Vec3::Y * FLOAT_HEIGHT;
        app.world_mut().entity_mut(b).insert((Position(body), Transform::from_translation(body)));
        app.update();
        ask(&mut app, link_b);
        assert_eq!(held_at(&app, b), Some(home), "second /stuck: the common room");
        // A third, still stuck: refused by the anchor's cooldown, no new hold.
        app.world_mut().entity_mut(b).remove::<(TpHold, TransitKindTag, TransitFrom)>();
        app.world_mut().entity_mut(b).insert((Position(home + Vec3::Y * FLOAT_HEIGHT), Transform::from_translation(home)));
        ask(&mut app, link_b);
        assert_eq!(held_at(&app, b), None, "the anchor's cooldown");
    }
}
