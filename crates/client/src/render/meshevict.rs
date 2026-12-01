//! Far mesh eviction under VRAM pressure (docs/design/transitions.md §10b, RC26).
//!
//! Owner flight (RC25): the guard cut the texture pool to 500 MiB (blurry textures everywhere)
//! while mesh slabs held ~2.3 GB and 895 of 1,121 MiB of tier meshes sat in tiers more than
//! 150 m from the camera. Far LODs are the cheaper loss: a building 300 m away drawing its LOD1
//! (or LOD2) instead of its LOD0 is barely visible; a 500 MiB pool blurs every surface near you.
//!
//! The guard's order under pressure is now:
//! 1. warm tiers (nothing on screen; `vram::warm_drop_due`);
//! 2. **far meshes**: this governor turns [`pressure`] on, and `world::tier::lod0_residency`
//!    evicts the LOD0 and then the LOD1 glbs of multi-LOD meshes whose every instance is beyond
//!    the evict line (≥ [`NEAR_M`] + a 3 s broom lead + a hysteresis band; see
//!    `tier::far_evict_lines`), reusing the reach-based LOD0 eviction path (the next LOD draws
//!    from 0 m meanwhile: never a hole). Nothing within [`NEAR_M`] is ever evicted;
//! 3. the texture pool, last: its cuts are held ([`pool_cut_deferred`]) while far meshes are
//!    still being evicted, up to [`MAX_DEFER_S`] (or [`HARD_DEFER_S`] over the hard 85 % budget,
//!    where OOM is the risk).
//!
//! RC27 (render-135 R3, OPENHL_VRAM_BUDGET_MIB=3800): 12 s after "ON", during the initial world
//! load, the pool was cut 1500 -> 1000 MiB with 297 candidates a poll earlier. The streamed tiers
//! evict faster than they arrive, so the candidate count dips to 0 between waves (then 494 again),
//! and "no candidates and settled" read as "the mesh lever is spent". While the world is **warming
//! up** (the initial set not ready, or [`WARMUP_TAIL_S`] after it: tiers and proxies keep arriving
//! and every spike is transient) cuts are held whatever the candidate count, for at most
//! [`WARMUP_DEFER_S`] since pressure began, unless the driver is near paging (real paging) or the
//! hard cap ([`HARD_DEFER_S`], over the card's 85 % / the driver's budget) is reached.
//!
//! Pressure holds at least [`MIN_ON_S`] and ends once our use plus what was evicted (it comes
//! back when pressure ends) has had [`EXIT_MARGIN_MIB`] of room for [`EXIT_CALM_S`]: the
//! returning meshes must not push us straight back over.
//!
//! `OPENHL_FAR_MESH_EVICT=0` = off (old order: pool cut first), `=force` = pressure always on
//! (a live check of the tier side without a card at its budget). `OPENHL_FAR_MESH_DEFER_S`
//! overrides [`MAX_DEFER_S`].

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use bevy::prelude::*;

/// Nothing whose nearest surface is within this of the camera is evicted (m; the stream's far
/// distance `OPENHL_INTERIOR_FAR_M` and the RC23 far-tier shed use the same 150 m).
pub const NEAR_M: f32 = 150.0;
/// Pressure holds at least this long once on.
pub const MIN_ON_S: f32 = 20.0;
/// Room (MiB) under the live budget, with the evicted meshes counted back in, before it ends.
pub const EXIT_MARGIN_MIB: f32 = 256.0;
/// …for this long.
pub const EXIT_CALM_S: f32 = 15.0;
/// After the last eviction, the slabs need this long to compact and show the freed memory.
pub const SETTLE_S: f32 = 6.0;
/// Longest a pool cut waits for far-mesh eviction (s).
pub const MAX_DEFER_S: f32 = 45.0;
/// …and over the hard (85 %) budget, where the risk is an allocation failing.
pub const HARD_DEFER_S: f32 = 10.0;

/// The world keeps streaming in for this long after its initial set is ready (s).
pub const WARMUP_TAIL_S: f32 = 45.0;
/// Longest a warm-up hold on pool cuts lasts since pressure began (s; the hard cap still applies).
pub const WARMUP_DEFER_S: f32 = 90.0;

static PRESSURE: AtomicBool = AtomicBool::new(false);
/// Tier side (`lod0_residency`, every pass): resident tracks beyond the evict line.
pub static CANDIDATES: AtomicU32 = AtomicU32::new(0);
/// Tier side: CPU-side bytes of the LOD glbs evicted by pressure and not yet reloaded.
pub static EVICTED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Tier side: bytes the current candidates would free (their LOD0 / LOD1 meshes).
pub static CANDIDATE_BYTES: AtomicU64 = AtomicU64::new(0);

/// The far-mesh lever engages only when its candidates and what it already evicted add up to at
/// least this (MiB). Parity audit run A (docs/design/hl-pipeline-parity.md §7.4): 654 evictions,
/// 184 reloads and 917 handover waits freed 2–14 MiB (~8 KiB a LOD1 glb): blinks, and pool cuts
/// held, for nothing. `OPENHL_FAR_MESH_MIN_MIB` overrides; 0 = the RC26 rule (any candidate).
pub const MIN_LEVER_MIB: f32 = 64.0;

pub fn min_lever_mib() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FAR_MESH_MIN_MIB").ok().and_then(|v| v.parse::<f32>().ok()).map_or(DEFAULT_MIN_LEVER_MIB, |v| v.max(0.0)))
}

/// On by default since RC30 (parity §7.6–7.7); `OPENHL_FAR_MESH_MIN_MIB=0` = the RC26 rule.
const DEFAULT_MIN_LEVER_MIB: f32 = MIN_LEVER_MIB;

/// Is the lever worth pulling (pure)? `candidate_mib` = what the candidates would free,
/// `evicted_mib` = what is already out; `min_mib` = [`min_lever_mib`].
pub fn lever_worth(candidate_mib: f32, evicted_mib: f32, min_mib: f32) -> bool {
    min_mib <= 0.0 || candidate_mib + evicted_mib >= min_mib
}
/// Tier side: evictions by pressure so far (a change = an eviction happened).
pub static EVICTIONS: AtomicU64 = AtomicU64::new(0);
/// Tier side: reloads of pressure-evicted LODs so far.
pub static RELOADS: AtomicU64 = AtomicU64::new(0);
/// Tier side (RC27): LOD handovers that waited a pass for their stand-in (an eviction for the next
/// LOD to unpark and get its material, a reload for the new LOD's material): each was a blink before.
pub static HANDOVER_WAITS: AtomicU64 = AtomicU64::new(0);

/// The tier streamer's read: evict far LOD0/LOD1 meshes now.
pub fn pressure() -> bool {
    PRESSURE.load(Ordering::Relaxed)
}

pub fn enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FAR_MESH_EVICT").map_or(true, |v| v != "0"))
}

pub fn forced() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FAR_MESH_EVICT").is_ok_and(|v| v == "force"))
}

fn max_defer_s() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_FAR_MESH_DEFER_S").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_DEFER_S))
}

/// Is there room to let the evicted meshes come back? Our use plus the evicted bytes leaves
/// [`EXIT_MARGIN_MIB`] under the live budget, and the driver is not near paging.
pub fn has_room(used: f32, budget: f32, evicted_mib: f32, paging: bool) -> bool {
    !paging && used + evicted_mib + EXIT_MARGIN_MIB <= budget
}

/// One guard poll of the pressure hysteresis (pure). `pressure` = over the live budget or near
/// paging now; `room_for_s` = how long [`has_room`] has held (0 when it does not).
pub fn evict_next(on: bool, pressure: bool, on_for_s: f32, room_for_s: f32) -> bool {
    if on { !(on_for_s >= MIN_ON_S && room_for_s >= EXIT_CALM_S) } else { pressure }
}

/// Is a texture-pool cut held for far-mesh eviction (pure)? While pressure is on and either far
/// meshes are left to evict or the last eviction has not settled, for at most `max_defer_s`
/// since pressure began ([`HARD_DEFER_S`] when `over_own`: our use above the card's hard 85 %
/// budget or the driver's budget).
///
/// `warming` (the initial world load and its tail) holds the cut whatever the candidate count,
/// up to [`WARMUP_DEFER_S`] (or `max_defer_s` if longer), but never while `paging` (the driver is
/// near its budget: real paging) and never past the hard cap.
pub fn pool_cut_deferred(on: bool, candidates: u32, since_evict_s: f32, on_for_s: f32, over_own: bool, max_defer_s: f32, warming: bool, paging: bool) -> bool {
    if !on {
        return false;
    }
    let lever_left = candidates > 0 || since_evict_s < SETTLE_S;
    let (held, limit) = if warming && !paging { (true, WARMUP_DEFER_S.max(max_defer_s)) } else { (lever_left, max_defer_s) };
    let limit = if over_own { HARD_DEFER_S.min(limit) } else { limit };
    held && on_for_s < limit
}

/// Is the world still warming up? `ready_for_s` = how long the initial set has been ready (None
/// while it is not).
pub fn warming_up(ready_for_s: Option<f32>) -> bool {
    ready_for_s.is_none_or(|s| s < WARMUP_TAIL_S)
}

/// The guard's state (a `Local` of `vram::guard`).
#[derive(Default)]
pub struct Governor {
    on: bool,
    changed: f32,
    room_since: Option<f32>,
    evictions: u64,
    last_evict: f32,
    last_log: f32,
    deferred_cuts: u32,
    ready_at: Option<f32>,
    /// The lever was worth pulling at the last poll ([`lever_worth`]).
    worth: bool,
}

impl Governor {
    /// One guard poll. Returns whether a texture-pool cut must wait (see [`pool_cut_deferred`]).
    /// `hard`: our use is over the card's hard 85 % budget or the driver's budget (OOM / paging
    /// risk), which shortens the defer to [`HARD_DEFER_S`].
    pub fn poll(&mut self, now: f32, used: f32, budget: f32, hard: bool, paging: bool, world_ready: bool) -> bool {
        if !enabled() {
            return false;
        }
        if !world_ready {
            self.ready_at = None;
        } else if self.ready_at.is_none() {
            self.ready_at = Some(now);
        }
        let warming = warming_up(self.ready_at.map(|t| now - t));
        let evicted_mib = EVICTED_BYTES.load(Ordering::Relaxed) as f32 / (1024.0 * 1024.0);
        let room_for = if has_room(used, budget, evicted_mib, paging) { now - *self.room_since.get_or_insert(now) } else {
            self.room_since = None;
            0.0
        };
        let n = EVICTIONS.load(Ordering::Relaxed);
        if n != self.evictions {
            self.evictions = n;
            self.last_evict = now;
        }
        let pressure_now = used > budget || paging;
        let on = forced() || evict_next(self.on, pressure_now, now - self.changed, room_for);
        let cand_mib = CANDIDATE_BYTES.load(Ordering::Relaxed) as f32 / (1024.0 * 1024.0);
        let worth = forced() || lever_worth(cand_mib, evicted_mib, min_lever_mib());
        // Below the minimum the tier side evicts nothing and the pool cut is not held for it.
        let cands = if worth { CANDIDATES.load(Ordering::Relaxed) } else { 0 };
        if on && self.on && (worth != self.worth) {
            self.worth = worth;
            PRESSURE.store(worth, Ordering::Relaxed);
            info!(
                "vram: far mesh eviction {}: candidates would free {cand_mib:.1} MiB + {evicted_mib:.1} MiB already out (minimum {:.0} MiB, OPENHL_FAR_MESH_MIN_MIB)",
                if worth { "engaged" } else { "idle (not worth it)" },
                min_lever_mib()
            );
        }
        if on != self.on {
            let held = now - self.changed;
            self.on = on;
            self.changed = now;
            self.deferred_cuts = 0;
            self.worth = worth;
            PRESSURE.store(on && worth, Ordering::Relaxed);
            if on {
                warn!(
                    "vram: far mesh eviction ON{}: {used:.0} MiB in use (budget {budget:.0}{}): LOD0/LOD1 meshes of instances beyond {NEAR_M:.0} m + a 3 s broom lead evict before the texture pool is cut ({cands} candidates; OPENHL_FAR_MESH_EVICT=0 = off)",
                    if forced() { " (forced)" } else { "" },
                    if paging { ", driver near paging" } else { "" }
                );
            } else {
                info!("vram: far mesh eviction OFF after {held:.0} s: {used:.0} MiB in use + {evicted_mib:.0} MiB evicted fits the budget {budget:.0} with {EXIT_MARGIN_MIB:.0} MiB to spare; far LODs reload");
            }
            self.last_log = now;
        } else if on && now - self.last_log >= 10.0 {
            self.last_log = now;
            info!(
                "vram: far mesh eviction on for {:.0} s: {evicted_mib:.0} MiB evicted ({} evictions, {} reloads, {} handover waits for a stand-in LOD), {cands} candidates left ({cand_mib:.1} MiB), {} pool cuts held",
                now - self.changed,
                n,
                RELOADS.load(Ordering::Relaxed),
                HANDOVER_WAITS.load(Ordering::Relaxed),
                self.deferred_cuts
            );
            if warming {
                info!("vram: world still warming up: pool cuts held for up to {WARMUP_DEFER_S:.0} s of pressure unless the driver nears paging");
            }
        }
        self.on && pool_cut_deferred(self.on, cands, now - self.last_evict, now - self.changed, hard, max_defer_s(), warming, paging)
    }

    /// The guard held a pool cut (for the periodic line).
    pub fn note_deferred(&mut self) {
        self.deferred_cuts += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The governor tests share the module's statics (CANDIDATES, PRESSURE, ...): one at a time.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// §10b ordering: under pressure the pool cut waits while far meshes remain to evict or the
    /// last eviction is settling, then (and only then, or after the defer limit) it may cut.
    #[test]
    fn pool_cut_waits_for_far_meshes() {
        // Pressure on, candidates left: held.
        assert!(pool_cut_deferred(true, 12, 100.0, 5.0, false, MAX_DEFER_S, false, false));
        // Nothing left to evict but the last eviction is settling: still held.
        assert!(pool_cut_deferred(true, 0, SETTLE_S - 1.0, 5.0, false, MAX_DEFER_S, false, false));
        // Mesh lever spent and settled: the texture pool is next.
        assert!(!pool_cut_deferred(true, 0, SETTLE_S, 5.0, false, MAX_DEFER_S, false, false));
        // The defer is bounded (the pool is the last lever, not no lever).
        assert!(!pool_cut_deferred(true, 12, 0.0, MAX_DEFER_S, false, MAX_DEFER_S, false, false));
        // Over the hard budget the bound is short.
        assert!(pool_cut_deferred(true, 12, 0.0, HARD_DEFER_S - 1.0, true, MAX_DEFER_S, false, false));
        assert!(!pool_cut_deferred(true, 12, 0.0, HARD_DEFER_S, true, MAX_DEFER_S, false, false));
        // Pressure off (or the switch off): never held.
        assert!(!pool_cut_deferred(false, 12, 0.0, 0.0, false, MAX_DEFER_S, false, false));
    }

    /// render-135 R3: during the initial load the candidates dipped to 0 between tier waves and the
    /// pool was cut 12 s into pressure. Warming up holds the cut with no candidates, but not under
    /// real paging, not past the hard cap, and not forever.
    #[test]
    fn warm_up_holds_pool_cuts_until_the_caps() {
        // No candidates, settled, 12 s in: cut when settled, held while warming.
        assert!(!pool_cut_deferred(true, 0, SETTLE_S + 5.0, 12.0, false, MAX_DEFER_S, false, false));
        assert!(pool_cut_deferred(true, 0, SETTLE_S + 5.0, 12.0, false, MAX_DEFER_S, true, false));
        // Real paging ends the warm-up hold (the normal rules apply again).
        assert!(!pool_cut_deferred(true, 0, SETTLE_S + 5.0, 12.0, false, MAX_DEFER_S, true, true));
        // The hard cap holds during warm-up.
        assert!(pool_cut_deferred(true, 0, 99.0, HARD_DEFER_S - 1.0, true, MAX_DEFER_S, true, false));
        assert!(!pool_cut_deferred(true, 0, 99.0, HARD_DEFER_S, true, MAX_DEFER_S, true, false));
        // Bounded: past WARMUP_DEFER_S the pool may cut.
        assert!(pool_cut_deferred(true, 0, 99.0, WARMUP_DEFER_S - 1.0, false, MAX_DEFER_S, true, false));
        assert!(!pool_cut_deferred(true, 0, 99.0, WARMUP_DEFER_S, false, MAX_DEFER_S, true, false));
        // Warm-up window: not ready, or within the tail.
        assert!(warming_up(None) && warming_up(Some(WARMUP_TAIL_S - 1.0)) && !warming_up(Some(WARMUP_TAIL_S)));
    }

    #[test]
    fn governor_warm_up_holds_a_dry_pool_cut() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = Governor::default();
        CANDIDATES.store(0, Ordering::Relaxed);
        EVICTIONS.store(0, Ordering::Relaxed);
        assert!(g.poll(100.0, 4000.0, 3800.0, false, false, false), "over budget, world not ready: held with no candidates");
        assert!(g.poll(100.0 + SETTLE_S + 6.0, 4000.0, 3800.0, false, false, true), "just ready: still warming");
        assert!(!g.poll(100.0 + WARMUP_TAIL_S + SETTLE_S + 60.0, 4000.0, 3800.0, false, false, true), "warm and dry: the pool may cut");
        PRESSURE.store(false, Ordering::Relaxed);
    }

    /// Hysteresis: on at pressure; off only after the minimum hold AND room (with the evicted
    /// meshes counted back) for the calm time; a dip back under budget is not room.
    #[test]
    fn lever_needs_enough_bytes() {
        // Run A: hundreds of ~8 KiB LOD1 glbs, a few MiB in all: not worth a blink each.
        assert!(!lever_worth(3.0, 2.0, MIN_LEVER_MIB));
        assert!(lever_worth(80.0, 0.0, MIN_LEVER_MIB));
        // Once engaged, what is already out keeps it engaged as the candidates drain.
        assert!(lever_worth(10.0, 60.0, MIN_LEVER_MIB));
        // 0 = the RC26 rule.
        assert!(lever_worth(0.0, 0.0, 0.0));
    }

    #[test]
    fn pressure_hysteresis() {
        assert!(evict_next(false, true, 0.0, 0.0));
        assert!(!evict_next(false, false, 0.0, 0.0));
        assert!(evict_next(true, false, MIN_ON_S - 1.0, 100.0), "minimum hold");
        assert!(evict_next(true, false, 100.0, EXIT_CALM_S - 1.0), "room not long enough");
        assert!(!evict_next(true, false, MIN_ON_S, EXIT_CALM_S));
        // 5000 used, 600 evicted, budget 5600: under budget but the evicted meshes would not fit.
        assert!(!has_room(5000.0, 5600.0, 600.0, false));
        assert!(has_room(5000.0, 5900.0, 600.0, false));
        assert!(!has_room(3000.0, 5900.0, 0.0, true), "near paging is never room");
    }

    #[test]
    fn governor_holds_cuts_then_releases() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Off by env in this process? Only `OPENHL_FAR_MESH_EVICT=0` disables; tests don't set it.
        let mut g = Governor::default();
        g.ready_at = Some(-1000.0); // long past the warm-up
        CANDIDATES.store(3, Ordering::Relaxed);
        // Worth pulling under the default 64 MiB minimum (RC30): 100 MiB of candidates.
        CANDIDATE_BYTES.store(100 << 20, Ordering::Relaxed);
        // Under budget: nothing held.
        assert!(!g.poll(0.0, 4000.0, 5000.0, false, false, true));
        // Over: pressure on, the cut waits.
        assert!(g.poll(2.0, 5200.0, 5000.0, false, false, true));
        assert!(pressure());
        // Candidates gone and the last eviction settled: the pool may cut.
        CANDIDATES.store(0, Ordering::Relaxed);
        assert!(!g.poll(2.0 + SETTLE_S + 1.0, 5200.0, 5000.0, false, false, true));
        assert!(pressure(), "pressure holds while over budget");
        PRESSURE.store(false, Ordering::Relaxed);
        CANDIDATE_BYTES.store(0, Ordering::Relaxed);
    }

    /// RC30 default: candidates worth less than the minimum neither evict nor hold a pool cut
    /// (parity §7.4: run A's 495 evictions for 9 MiB).
    #[test]
    fn governor_ignores_a_lever_worth_nothing() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        if min_lever_mib() <= 0.0 {
            return; // OPENHL_FAR_MESH_MIN_MIB=0 in the test environment
        }
        let mut g = Governor::default();
        g.ready_at = Some(-1000.0);
        CANDIDATES.store(300, Ordering::Relaxed);
        CANDIDATE_BYTES.store(9 << 20, Ordering::Relaxed);
        EVICTED_BYTES.store(0, Ordering::Relaxed);
        assert!(!g.poll(100.0, 5200.0, 5000.0, false, false, true), "9 MiB of candidates: the pool may cut");
        assert!(!pressure(), "and the tier side evicts nothing");
        CANDIDATES.store(0, Ordering::Relaxed);
        CANDIDATE_BYTES.store(0, Ordering::Relaxed);
        PRESSURE.store(false, Ordering::Relaxed);
    }
}
