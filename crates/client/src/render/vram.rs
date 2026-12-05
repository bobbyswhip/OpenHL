//! VRAM budget guard (docs/design/render-fidelity-plan.md §2.5).
//!
//! The tester's `living-2` run reached 7.6 GB on the 8 GB RTX 3070 and died with "Out of
//! Memory" in a mesh-slab resize. Three measures:
//!
//! - **Texture pool sized to the card** (HL `r.Streaming.LimitPoolSizeToVRAM=1` at High): the
//!   pool is capped at 37.5 % of the GPU's device-local memory (8 GB → HL High's 3000 MiB,
//!   6 GB → 2304, 4 GB → 1536), never below HL High's minimum (1000 MiB).
//! - **Live budget**: every 2 s the GPU allocator's report gives the process's real VRAM use
//!   (wgpu-hal's gpu-allocator, Vulkan and DX12 — no OS API). Above the budget (85 % of the
//!   card, `OPENHL_VRAM_BUDGET_MIB`), the texture pool gives back the excess (texstream drops
//!   the least-needed mips first), and grows back slowly once there is room again.
//! - **Mesh slabs**: Bevy's mesh slabs grow by copying into a buffer 1.5× bigger (old + new
//!   resident until the copy is done) up to 512 MiB, i.e. up to ~850 MiB transient for one
//!   resize. Capped at 128 MiB per slab (`OPENHL_MESH_SLAB_MAX_MIB`; was 256), the worst
//!   transient is ~320 MiB, and smaller slabs empty out (and are freed) more often when tiers
//!   unload (wpA-1: OOM in a slab resize after several views).
//! - **Slab compaction** (default ON since render-80, `OPENHL_MESH_COMPACT=0` = off; the relocate patch fixed farfield-1's valley artefact): the vendored allocator shrinks one mostly
//!   empty slab every 30 frames (tail shrink, or repack + re-extract of the moved meshes), so
//!   slabs give memory back after streaming churn instead of only growing.
//! - **Driver budget**: `VK_EXT_memory_budget`'s heap budget (other processes included) caps the
//!   live budget, minus [`DRIVER_HEADROOM_MIB`].
//!
//! Every 10 s (and on every pool change) it logs `vram: …` with the allocator's use, mesh slab
//! bytes and the pool. `OPENHL_VRAM_GUARD=0` = no live budget (the static cap stays).

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use bevy::{
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        mesh::allocator::{MeshAllocator, MeshAllocatorSettings},
        renderer::{RenderAdapter, RenderDevice},
    },
};

const MIB: u64 = 1024 * 1024;
/// HL High `r.Streaming.PoolSize.Minimum` (WindowsScalability.ini `[TextureQuality@2]`).
const POOL_FLOOR_MIB: f32 = 1000.0;
/// Pool cap as a fraction of the card (HL High 3000 MiB on 8 GB).
const POOL_FRACTION: f32 = 0.375;
/// Live budget as a fraction of the card.
const BUDGET_FRACTION: f32 = 0.85;
/// Pressure from the driver budget alone (our use under our own 85 %) never cuts the pool below
/// this fraction of the card-sized cap (1500 MiB on 8 GB). See [`next_pool`].
const SOFT_FLOOR_FRACTION: f32 = 0.5;
/// The pool grows back (+[`POOL_STEP_MIB`] per 2 s poll) once use is this far under the budget.
const GROW_MARGIN_MIB: f32 = 256.0;
const POOL_STEP_MIB: f32 = 128.0;
/// A cut counts as drained once texstream's committed bytes are within this of the pool.
const DRAIN_SLACK_MIB: f32 = 32.0;

/// The texture pool after one 2 s guard poll (all MiB). `committed` is texstream's committed
/// bytes, `own` our own 85 % budget (OOM protection), `budget` the live budget (≤ `own`; the
/// driver's view caps it).
///
/// Owner play-test 2026-10-04 (client3): the pool fell 3000 → 1000 MiB in 26 s and never came
/// back, while the plan wanted 1.0–1.3 GB (mip thrash = the terrain flicker). The driver's usage
/// counts the GPU allocator's *reserved* memory, ~2 GB above what is allocated (freed mips don't
/// free their memory blocks), so every cut lowered `used` and the budget alike and the overrun
/// never went away. Now:
/// - a cut waits until the previous one has drained (texstream committed ≤ pool);
/// - an overrun of the driver budget alone (other processes, allocator slack) cuts no lower than
///   the soft floor, and a pool below it (after a hard cut) grows back to it. HL itself sizes the
///   pool from the card (`r.Streaming.LimitPoolSizeToVRAM`), not from other processes' use; past
///   the driver budget the OS pages, it doesn't fail;
/// - only our own budget (real OOM risk) cuts down to HL's 1000 MiB floor;
/// - growth resumes at [`GROW_MARGIN_MIB`] (was 512) under the budget.
pub fn next_pool(pool: f32, committed: f32, used: f32, budget: f32, own: f32, cap: f32) -> f32 {
    let soft_floor = soft_floor(cap);
    let drained = committed <= pool + DRAIN_SLACK_MIB;
    let cut = |over: f32, floor: f32| if drained { (pool.min(committed) - over - POOL_STEP_MIB).max(floor).min(pool) } else { pool };
    if used > own {
        cut(used - own, POOL_FLOOR_MIB)
    } else if used > budget {
        if pool < soft_floor { (pool + POOL_STEP_MIB).min(soft_floor) } else { cut(used - budget, soft_floor) }
    } else if used < budget - GROW_MARGIN_MIB {
        (pool + POOL_STEP_MIB).min(cap).min(slack_ceiling(committed, used, budget, cap).max(pool))
    } else {
        pool
    }
}

/// RC26 (render-134 G, X1A/X1B): hovering in the open, texstream committed ~890 MiB of a 3000 MiB
/// pool, and the pool had grown there step by step because *current* use (4455 of a 6243 MiB
/// budget) left room. That room was measured with the pool almost empty: a `/tp` back into the
/// castle then filled it (+1.7 GB of mips) on top of +0.5 GB of mesh slabs and GI in ~10 s, and
/// the driver went 4821 → 7198 MiB (past its budget; far-tier shed, pool cut 3000 → 1825).
/// Uncommitted pool may claim only [`SLACK_ROOM_SHARE`] of the room under the live budget; the
/// rest is kept for the meshes a streaming burst brings with its textures. A pool that is in use
/// (committed ≈ pool) grows as before. Never below the soft floor. `OPENHL_POOL_SLACK_CAP=0` = off.
pub fn slack_ceiling(committed: f32, used: f32, budget: f32, cap: f32) -> f32 {
    if !slack_cap_enabled() {
        return f32::INFINITY;
    }
    (committed + (budget - used).max(0.0) * SLACK_ROOM_SHARE).max(soft_floor(cap))
}

/// The share of the live budget's free room an uncommitted texture pool may claim.
const SLACK_ROOM_SHARE: f32 = 0.5;

fn slack_cap_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_POOL_SLACK_CAP").map_or(true, |v| v != "0"))
}

/// The pool's soft floor for a card-sized cap (1500 MiB on 8 GB; HL's floor on small cards).
pub fn soft_floor(cap: f32) -> f32 {
    (cap * SOFT_FLOOR_FRACTION).max(POOL_FLOOR_MIB).min(cap)
}

/// RC5 L4 (render-103: the central hall's pool loaded at the 3000 MiB cap, then the guard cut it
/// 3000 → 1500 → 1109 → 1000 → 639 MiB). Every cut freed textures but not the 16 MiB allocator
/// blocks they sat in (a few long-lived textures pin each block): reserved went 4812 → 6001 MiB
/// while allocated rose ~350, 66 blocks ended under 25 % used (952 MiB reserved, 97 used), and the
/// driver (which counts reserved) stayed at 6.2-6.3 of 6.8 GB until WDDM demoted us to shared
/// memory. Now the pool starts at its soft floor and grows only after the driver budget has been
/// steady for [`RAMP_STABLE_S`], one step per [`RAMP_STEP_S`], so it creeps up to what fits
/// instead of overshooting and fragmenting on the way back down. `OPENHL_POOL_RAMP=0` = old rule
/// (start at the cap, grow a step every 2 s poll).
fn pool_ramp() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_POOL_RAMP").map_or(true, |v| v != "0"))
}

/// The driver budget, our use vs the live budget and the pool must be quiet this long before the
/// pool grows.
const RAMP_STABLE_S: f32 = 60.0;
/// At most one [`POOL_STEP_MIB`] of growth per this many seconds (was every 2 s poll).
const RAMP_STEP_S: f32 = 10.0;
/// Calm needed before a pool cut below HL's floor returns to the floor (see [`ramp_gate`]).
const FLOOR_RETURN_CALM_S: f32 = 15.0;
/// A driver budget move bigger than this restarts the calm clock (other processes came or went).
const RAMP_BUDGET_JITTER_MIB: f32 = 128.0;

/// L4 growth gate: a grow (`want > pool`) waits for [`RAMP_STABLE_S`] of calm and
/// [`RAMP_STEP_S`] since the last grow, and is one step at most. Cuts pass unchanged.
pub fn ramp_gate(want: f32, pool: f32, calm_s: f32, since_grow_s: f32) -> f32 {
    if want <= pool {
        want
    } else if pool < POOL_FLOOR_MIB - 1.0 {
        // RC6 (render lead v22, render-110: a long /tp's paging cut left the courtyard on 568 MiB
        // against a ~1950 MiB plan for minutes): below HL's floor, return to the floor in one
        // step after a short calm (the caller already refuses growth near paging).
        if calm_s < FLOOR_RETURN_CALM_S { pool } else { want.min(POOL_FLOOR_MIB) }
    } else if calm_s < RAMP_STABLE_S || since_grow_s < RAMP_STEP_S {
        pool
    } else {
        want.min(pool + POOL_STEP_MIB)
    }
}

/// RC5 L4: the guard counts the allocator's *reserved* bytes (what the driver budget and WDDM's
/// residency see), not its allocated bytes. With a driver budget the live budget's cut maths is
/// the same either way (`live_budget` re-bases on `used`); what changes is our own 85 % check and
/// every logged "in use" figure, which no longer hide ~1-1.5 GB of fragmented blocks.
/// `OPENHL_VRAM_MEASURE=allocated` = old count.
fn measure_reserved() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_MEASURE").map_or(true, |v| v != "allocated"))
}

/// Last-resort floor (MiB) while the OS is paging us and everything else is already given back
/// (RC3 render-96 H2d: central hall on an 8 GB card with ~700 MiB of other processes' VRAM, the
/// pool pinned at HL's 1000 MiB floor, driver 6693 of 6553 MiB: p50 20 -> 65 ms, no recovery).
/// Blurrier far textures beat a paged-out frame time. `OPENHL_VRAM_PAGING_FLOOR_MIB` overrides;
/// 1000 or more turns the extra cut off.
fn paging_floor_mib() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_PAGING_FLOOR_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or(500.0))
}

/// The pool's cut below HL's floor while the driver is near paging: the pool sits at (or under)
/// its floor, our use is over the live budget, and the last cut has drained. `None` = no change.
pub fn paging_cut(pool: f32, committed: f32, used: f32, budget: f32, floor: f32) -> Option<f32> {
    let drained = committed <= pool + DRAIN_SLACK_MIB;
    if !drained || used <= budget || pool > POOL_FLOOR_MIB + 1.0 || floor >= pool {
        return None;
    }
    let want = (pool.min(committed) - (used - budget) - POOL_STEP_MIB).max(floor).min(pool);
    (want < pool - 1.0).then_some(want)
}

/// Mesh slab bytes / count, written by the render world.
#[derive(Resource, Clone, Default)]
pub struct MeshSlabStats(Arc<(AtomicU64, AtomicU64)>);

/// The render world's `GpuImage`s (count, bytes), sampled every 120 frames. Set against the GPU
/// allocator's texture count it splits a texture leak into "render assets never removed" (the
/// counts agree) vs "views held by stale bind groups" (the allocator holds more): render-9b grew
/// from 8.4k to 12.1k unlabeled textures in 90 s of flight while the main world held ~7k images.
#[derive(Resource, Clone, Default)]
pub struct GpuImageStats(Arc<[AtomicU64; 8]>);

/// render-12 leak audit (vendored bevy_pbr `openhl_audit`), written by the render world every
/// 600 frames and logged with the 30 s breakdown: per bindless material type, how many material
/// slots hold a stale view (GpuImage gone) and whether the render world still lists them
/// (*mapped*: never re-prepared) or not (*orphan*: nothing will free them), plus each type's
/// retry queue (materials waiting on `RetryNextUpdate`) and the GpuImage upload queue.
#[derive(Resource, Clone, Default)]
pub struct LeakAudit(pub Arc<std::sync::Mutex<String>>);

#[derive(Resource, Default)]
pub struct VramState {
    /// Device-local memory of the GPU (MiB), when the backend tells us.
    pub total_mib: Option<f32>,
    /// The process's GPU memory at the last poll (MiB): the allocator's reserved bytes (L4,
    /// [`measure_reserved`]), or its allocated bytes.
    pub used_mib: Option<f32>,
    /// The allocator's allocated bytes at the last poll (MiB), for the logs.
    pub allocated_mib: Option<f32>,
    /// L4 ramp: when the guard last saw pressure (a cut, over budget, near paging, the driver
    /// budget moving), when the pool last grew, and the driver budget at the last poll.
    calm_since: f32,
    last_grow: f32,
    last_driver_budget: Option<f32>,
    /// The pool texstream had before we touched it, and the card-sized cap.
    base_pool: Option<f32>,
    cap: f32,
    last_poll: f32,
    last_log: f32,
    /// The driver's view at the last poll (MiB): this process's device-heap usage and the budget
    /// the OS gives it (other processes included; `VK_EXT_memory_budget`, None without it). The
    /// hardware governor measures against these (render-128 COLDD).
    pub driver_used_mib: Option<f32>,
    pub driver_budget_mib: Option<f32>,
    /// The texture pool is held: the last cut drained but freed (almost) none of the allocator's
    /// memory ([`cut_effective`]), so cutting further would only churn textures. The governor
    /// treats this like a pool at its floor (its tier step is the next lever).
    pub pool_cut_stalled: bool,
    /// The last pool cut awaiting judgement: (when, `used` before, pool before, pool after).
    last_cut: Option<(f32, f32, f32, f32)>,
    /// rc176: the texture side of the allocator ([`texture_reserved_mib`]) when the last cut was made.
    cut_tex_before: Option<f32>,
    /// No pool cuts before this time (a stalled cut's hold).
    cut_hold_until: f32,
    /// render-132: the far-tier shed (see [`FAR_TIER_SHED`]), when it last changed, and since
    /// when our use has been under the exit line.
    pub far_shed: bool,
    far_shed_changed: f32,
    far_shed_under_since: Option<f32>,
    /// RC28b: textures outside the streamer's pool at the last poll (MiB; None before the render
    /// world's first sample), and when a withheld pool growth was last logged.
    pub outside_pool_mib: Option<f32>,
    last_ceiling_log: f32,
    /// rc176: where the allocator's memory sat at the last poll, and the `vram split:` line's
    /// clock (every 10 s; every poll for 30 s after a pool change).
    pub split: Option<AllocSplit>,
    split_burst_until: f32,
    last_split_log: f32,
}

/// A pool cut must lower the allocator's use by at least this fraction of its size, once
/// texstream has drained to it, or the pool lever is held (see [`cut_effective`]).
const CUT_EFFECT_MIN: f32 = 0.25;
/// How long the pool is held after an ineffective cut.
const CUT_STALL_HOLD_S: f32 = 60.0;
/// Polls after a cut before it is judged (texstream drains in one or two; wgpu destroys the
/// textures a few frames after their last use).
const CUT_JUDGE_AFTER_S: f32 = 4.0;

/// Did a texture-pool cut of `cut_mib` give memory back? render-128 COLDD (RC19, start-minimised
/// cold run): after the viewless hook let the cameras back, the driver budget had sunk under our
/// use and the guard cut 1884 → 1520 → 1500 → 1093 → 1000 → 500 MiB in 40 s. Texstream drained
/// every cut (resident 1695 → 468 MiB, ~4k swaps, ~6k material updates) but the allocator's
/// reserved use rose 5504 → 5987 MiB and the driver's 5829 → 6728 of 6714: the freed chains left
/// their blocks pinned while the smaller chains and rebound materials took new ones. The next
/// mesh-slab resize hit the limit ("Out of Memory", quit). A cut that frees nothing is not
/// repeated: the pool is held for [`CUT_STALL_HOLD_S`] and the governor is told.
pub fn cut_effective(used_before: f32, used_now: f32, cut_mib: f32) -> bool {
    cut_mib <= 0.0 || used_before - used_now >= cut_mib * CUT_EFFECT_MIN
}

/// rc176: the allocator memory a texture cut can give back (MiB): textures in blocks of their own
/// plus every shared block (textures and small buffers share them). Mesh slabs, render targets
/// and the other own-block buffers are left out, so a slab growing in flight during the cut's
/// judgement (rc175 A2: slabs 2175 → 2459 MiB in the 14 s around the 1500 → 1000 cut) no longer
/// reads as "the cut freed nothing".
pub fn texture_reserved_mib(s: &AllocSplit) -> f32 {
    mib(s.own_tex + s.shared_reserved) as f32
}

/// rc176: what a cut is judged by: (before, now, label). The allocator's texture side when known
/// (meshes streaming in meanwhile no longer hide what the cut freed); `OPENHL_VRAM_CUT_JUDGE=total`
/// = the whole allocator (before rc176).
fn cut_measure(st: &VramState, used_before: f32, used: f32) -> (f32, f32, &'static str) {
    match (cut_judge_textures(), st.cut_tex_before, st.split.as_ref().map(texture_reserved_mib)) {
        (true, Some(b), Some(a)) => (b, a, "of texture memory"),
        _ => (used_before, used, "of allocator memory"),
    }
}

/// rc176: wgpu destroys a swapped-out chain only after its last bind group and submission are
/// gone, so a drained cut keeps giving memory back for 10-15 s (rc176 A2, 1500 → 1000 in flight:
/// 122 MiB after 4 s, 437 after 14 s, 474 after 16 s). An effective cut is judged at once; one
/// that has not freed enough yet is given until [`CUT_JUDGE_MAX_S`] before it counts as stalled.
/// `OPENHL_VRAM_CUT_JUDGE=total`: judged at [`CUT_JUDGE_AFTER_S`] as before.
fn cut_judgement_due(st: &VramState, since_s: f32, used_before: f32, used: f32, cut_mib: f32) -> bool {
    if !cut_judge_textures() || since_s >= CUT_JUDGE_MAX_S {
        return true;
    }
    let (before, after, _) = cut_measure(st, used_before, used);
    cut_effective(before, after, cut_mib)
}

/// The latest a drained cut is judged (see [`cut_judgement_due`]).
const CUT_JUDGE_MAX_S: f32 = 20.0;

/// `OPENHL_VRAM_CUT_JUDGE=total`: judge a pool cut by the whole allocator's use (before rc176).
fn cut_judge_textures() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_CUT_JUDGE").map_or(true, |v| v != "total"))
}

pub struct VramPlugin;

impl Plugin for VramPlugin {
    fn build(&self, app: &mut App) {
        let stats = MeshSlabStats::default();
        let gpu_images = GpuImageStats::default();
        let audit = LeakAudit::default();
        app.insert_resource(stats.clone())
            .insert_resource(gpu_images.clone()).insert_resource(audit.clone()).init_resource::<VramState>().add_systems(Update, (guard, breakdown, window_state_log));
        // RC35 red-patch diagnostics (`OPENHL_INPLACE_DIAG=1`): see `inplace_watch`.
        if inplace_diag() {
            app.add_systems(Update, inplace_watch);
        }
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            let max = std::env::var("OPENHL_MESH_SLAB_MAX_MIB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(128).clamp(32, 1024);
            let mut settings = MeshAllocatorSettings::default();
            settings.slab_allocator_settings.max_slab_size = max * MIB;
            settings.slab_allocator_settings.large_threshold = settings.slab_allocator_settings.large_threshold.min(max * MIB / 2);
            // Slab compaction (vendored bevy_render patch, render-fidelity-plan §2.19): one mostly
            // empty slab (< 50 % live, ≥ 8 MiB) shrinks every 30 frames; moved meshes re-extract.
            settings.slab_allocator_settings.compaction.enabled = compaction_enabled();
            // rc176: slabs are compacted up to 70 % live (was 50 %): flight grew the general slabs
            // to 2.0-2.5 GB for 1.6-1.9 GB of live meshes (A2: 412 MiB slack), and a slab at 50-70 %
            // was never shrunk. `OPENHL_MESH_COMPACT_OCC=<0.1..0.9>` sets it; 0.5 = before rc176.
            let occ = std::env::var("OPENHL_MESH_COMPACT_OCC").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| (0.1..=0.9).contains(v)).unwrap_or(0.7);
            let c = &mut settings.slab_allocator_settings.compaction;
            c.max_occupancy = occ;
            // The gain a compaction must reach shrinks with it (at 70 % live a 1.25x-headroom repack gains 12.5 %).
            c.min_gain = c.min_gain.min(1.0 - occ * c.headroom).max(0.1);
            render_app
                .insert_resource(settings)
                .insert_resource(stats)
                .insert_resource(gpu_images.clone())
                .insert_resource(audit)
                .init_resource::<PrepareWatch>()
                .add_systems(Render, (slab_stats, gpu_image_stats, leak_audit, view_census, gpu_latency).in_set(RenderSystems::Cleanup))
                .add_systems(Render, inplace_probe.in_set(RenderSystems::Cleanup))
                // render-132: bracket Bevy's prepare-resources sets (see `PrepareWatch`).
                .add_systems(
                    Render,
                    (
                        prepare_watch_start.after(RenderSystems::PhaseSort).before(RenderSystems::Prepare),
                        prepare_watch_end.after(RenderSystems::PrepareResourcesFlush).before(RenderSystems::PrepareBindGroups),
                    ),
                );
        }
    }
}

/// Slab compaction is ON by default; `OPENHL_MESH_COMPACT=0` is the kill switch. It was opt-in
/// after farfield-1 (a valley shot 0.8 s after a repack showed missing ground and stretched strips:
/// stale instance offsets). The vendored relocate patch fixed that; render-80 V (r75, compaction on)
/// had 0 offset mismatches in 103 audit lines over the farfield valleys and a full flight, no
/// artefacts, 109 compactions reclaiming 3028 MiB (slabs max 2006 MiB against 2.0-2.2 GB before).
fn guard_warm_drop() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_GUARD_WARM_DROP").map_or(true, |v| v != "0"))
}

fn compaction_enabled() -> bool {
    !std::env::var("OPENHL_MESH_COMPACT").is_ok_and(|v| v == "0")
}

fn slab_stats(alloc: Option<Res<MeshAllocator>>, stats: Res<MeshSlabStats>, mut frame: Local<u32>) {
    if let Some(a) = alloc {
        stats.0.0.store(a.slabs_size(), Ordering::Relaxed);
        stats.0.1.store(a.slab_count() as u64, Ordering::Relaxed);
        // rc176: slab occupancy (vendored bevy_render `openhl_occupancy`), every 60 frames.
        *frame = frame.wrapping_add(1);
        if frame.is_multiple_of(60) {
            let (cap, live, high, large) = a.openhl_occupancy();
            for (s, v) in SLAB_OCCUPANCY.iter().zip([cap, live, high, large]) {
                s.store(v, Ordering::Relaxed);
            }
        }
    }
}

/// rc176: mesh slab occupancy from the render world (bytes): general slab buffers, live data in
/// them, their high-water marks, large-object slabs.
static SLAB_OCCUPANCY: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// rc176: where the GPU allocator's memory sits, from one report (bytes). *Shared* blocks hold
/// several allocations (4 MiB by default, `adapter::memory_hints`); *own* blocks hold one
/// allocation of their exact size (bigger than a block, or `OPENHL_VK_OWN_BLOCK_KIB`), so freeing
/// it hands the memory back to the driver at once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AllocSplit {
    pub shared_blocks: u64,
    pub shared_reserved: u64,
    pub shared_used: u64,
    /// Of `shared_used`: textures (wgpu's "Unlabeled texture": Bevy images, streamed or not).
    pub shared_tex: u64,
    pub own_blocks: u64,
    pub own_tex: u64,
    pub own_slab: u64,
    pub own_other: u64,
    /// wgpu's staging buffers (uploads in flight), wherever they sit.
    pub staging: u64,
    /// Shared blocks under a quarter used: count, reserved.
    pub low_blocks: u64,
    pub low_reserved: u64,
}

/// [`AllocSplit`] of one allocator report (pure).
pub fn alloc_split(r: &wgpu::AllocatorReport) -> AllocSplit {
    let allocs: Vec<(&str, u64)> = r.allocations.iter().map(|a| (a.name.as_str(), a.size)).collect();
    let blocks: Vec<(u64, std::ops::Range<usize>)> = r.blocks.iter().map(|b| (b.size, b.allocations.clone())).collect();
    split_blocks(&blocks, &allocs)
}

/// [`alloc_split`] over (block size, its allocations' range) and (name, size) (pure).
fn split_blocks(blocks: &[(u64, std::ops::Range<usize>)], all: &[(&str, u64)]) -> AllocSplit {
    let mut s = AllocSplit::default();
    for (size, range) in blocks {
        let allocs = all.get(range.clone()).unwrap_or(&[]);
        let used: u64 = allocs.iter().map(|a| a.1).sum();
        s.staging += allocs.iter().filter(|a| a.0.starts_with("(wgpu internal) Staging")).map(|a| a.1).sum::<u64>();
        if let [a] = allocs
            && a.1 == *size
        {
            s.own_blocks += 1;
            if a.0 == "Unlabeled texture" {
                s.own_tex += a.1;
            } else if a.0.contains("mesh slab") {
                s.own_slab += a.1;
            } else {
                s.own_other += a.1;
            }
        } else {
            s.shared_blocks += 1;
            s.shared_reserved += size;
            s.shared_used += used;
            s.shared_tex += allocs.iter().filter(|a| a.0 == "Unlabeled texture").map(|a| a.1).sum::<u64>();
            if used * 4 < *size {
                s.low_blocks += 1;
                s.low_reserved += size;
            }
        }
    }
    s
}

/// rc176: the `vram split:` line (all MiB).
fn split_line(s: &AllocSplit, driver: Option<(f32, f32)>, reserved: f32) -> String {
    let (cap, live, high, large) = (
        mib(SLAB_OCCUPANCY[0].load(Ordering::Relaxed)),
        mib(SLAB_OCCUPANCY[1].load(Ordering::Relaxed)),
        mib(SLAB_OCCUPANCY[2].load(Ordering::Relaxed)),
        mib(SLAB_OCCUPANCY[3].load(Ordering::Relaxed)),
    );
    format!(
        "vram split: shared blocks {} = {:.0} MiB reserved, {:.0} used ({:.0} textures), {:.0} free; {} under 25 % used ({:.0} MiB) | own blocks {}: textures {:.0}, mesh slabs {:.0}, other {:.0} | staging {:.0} | mesh slabs: general {cap:.0} MiB, live {live:.0}, high-water {high:.0}; large {large:.0} | driver minus allocator {} | memory objects {}",
        s.shared_blocks,
        mib(s.shared_reserved),
        mib(s.shared_used),
        mib(s.shared_tex),
        mib(s.shared_reserved.saturating_sub(s.shared_used)),
        s.low_blocks,
        mib(s.low_reserved),
        s.own_blocks,
        mib(s.own_tex),
        mib(s.own_slab),
        mib(s.own_other),
        mib(s.staging),
        driver.map_or("n/a".into(), |(u, _)| format!("{:.0}", u - reserved)),
        s.shared_blocks + s.own_blocks
    )
}

/// Render views by kind, logged every 30 s and whenever the total moves by 8+ (owner play-test,
/// Hogsmeade: command encoders 35 → ~300 a frame with render passes flat; every view runs each
/// view system, so this names where extra views come from).
/// render-102 (hall slow state: `surface acquire` 60 ms, the 3D engine 80-89 % busy, yet the labelled
/// GPU passes sum to ~13 ms): how long after the frame's submit the GPU reports it done
/// (`Queue::on_submitted_work_done`). Fast state ~ the frame's own GPU time; a backlog or a
/// stalled GPU shows as 30-60 ms. [ns sum, count, max ns, samples over 33 ms].
static GPU_DONE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn gpu_latency(queue: Res<bevy::render::renderer::RenderQueue>, mut n: Local<u32>) {
    // One callback in flight per 4 frames is plenty and keeps the overhead nil.
    *n += 1;
    if !(*n).is_multiple_of(4) {
        return;
    }
    let t0 = std::time::Instant::now();
    queue.0.on_submitted_work_done(move || {
        let ns = t0.elapsed().as_nanos() as u64;
        GPU_DONE[0].fetch_add(ns, Ordering::Relaxed);
        GPU_DONE[1].fetch_add(1, Ordering::Relaxed);
        GPU_DONE[2].fetch_max(ns, Ordering::Relaxed);
        if ns > 33_000_000 {
            GPU_DONE[3].fetch_add(1, Ordering::Relaxed);
        }
    });
}

fn view_census(
    views: Query<(Option<&bevy::render::camera::ExtractedCamera>, Option<&bevy::pbr::LightEntity>), With<bevy::render::view::ExtractedView>>,
    mut last: Local<(Option<std::time::Instant>, usize)>,
    mut frames: Local<u64>,
) {
    *frames += 1;
    let total = views.iter().count();
    let now = std::time::Instant::now();
    if last.0.is_some_and(|t| now.duration_since(t).as_secs() < 30) && total.abs_diff(last.1) < 8 {
        return;
    }
    *last = (Some(now), total);
    // Vendored bevy_pbr counters since the last census (render-36 B: +31 passes / +6 ms at dusk).
    let d: Vec<u64> = bevy::pbr::OPENHL_DIAG.iter().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    let n = (*frames).max(1) as f64;
    *frames = 0;
    info!(
        "render diag: local shadow lights reused {:.1}/frame, rendered {:.1}/frame | mesh re-extract {:.1}/frame ({:.1} no vertex slice) | material specialize {:.1}/frame, pending retries {:.1}/frame, despecialized {:.1}/frame, view wipes {} | ms/frame: prepare_lights {:.2}, shadow-view check {:.2}, specialize_shadows {:.2}, specialize_material_meshes {:.2} | orphan shadow views despawned {} | GPU submit->done {} | phase re-keys {} (entities re-binned under a new key; were orphaned before render-44), wipe orphans {} (bin entries no cache pointed at)",
        d[0] as f64 / n,
        d[1] as f64 / n,
        d[2] as f64 / n,
        d[3] as f64 / n,
        d[4] as f64 / n,
        d[5] as f64 / n,
        d[6] as f64 / n,
        d[7],
        d[8] as f64 / n / 1.0e6,
        d[9] as f64 / n / 1.0e6,
        d[10] as f64 / n / 1.0e6,
        d[11] as f64 / n / 1.0e6,
        d[12],
        {
            let c = GPU_DONE[1].swap(0, Ordering::Relaxed).max(1);
            let sum = GPU_DONE[0].swap(0, Ordering::Relaxed);
            let mx = GPU_DONE[2].swap(0, Ordering::Relaxed);
            let over = GPU_DONE[3].swap(0, Ordering::Relaxed);
            format!("{:.1} ms avg, {:.0} ms max, {over}/{c} over 33 ms", sum as f64 / c as f64 / 1.0e6, mx as f64 / 1.0e6)
        },
        bevy::render::render_phase::OPENHL_REKEYED.swap(0, std::sync::atomic::Ordering::Relaxed),
        bevy::render::render_phase::OPENHL_ORPHANS.swap(0, std::sync::atomic::Ordering::Relaxed)
    );
    let (mut cams, mut cascades, mut faces, mut spots, mut other) = (0, 0, 0, 0, 0);
    let mut point_lights = std::collections::HashSet::new();
    let mut dir_lights = std::collections::HashSet::new();
    for (cam, light) in &views {
        match (cam, light) {
            (Some(_), _) => cams += 1,
            (None, Some(bevy::pbr::LightEntity::Directional { light_entity, .. })) => {
                cascades += 1;
                dir_lights.insert(*light_entity);
            }
            (None, Some(bevy::pbr::LightEntity::Point { light_entity, .. })) => {
                faces += 1;
                point_lights.insert(*light_entity);
            }
            (None, Some(bevy::pbr::LightEntity::Spot { .. })) => spots += 1,
            (None, None) => other += 1,
        }
    }
    info!(
        "views: {total} = {cams} camera + {cascades} cascade ({} directional) + {faces} point face ({} point lights) + {spots} spot + {other} other",
        dir_lights.len(),
        point_lights.len()
    );
}

fn gpu_image_stats(
    images: Option<Res<bevy::render::render_asset::RenderAssets<bevy::render::texture::GpuImage>>>,
    allocators: Option<Res<bevy::pbr::MaterialBindGroupAllocators>>,
    stats: Res<GpuImageStats>,
    mut frame: Local<u32>,
) {
    *frame = frame.wrapping_add(1);
    if !frame.is_multiple_of(120) {
        return;
    }
    let Some(images) = images else { return };
    let (mut n, mut bytes) = (0u64, 0u64);
    let live_views: std::collections::HashSet<bevy::render::render_resource::TextureViewId> = images.iter().map(|(_, g)| g.texture_view.id()).collect();
    for (_, g) in images.iter() {
        n += 1;
        bytes += descriptor_bytes(&g.texture_descriptor.size, g.texture_descriptor.mip_level_count, g.texture_descriptor.format, g.texture_descriptor.dimension);
    }
    stats.0[0].store(n, Ordering::Relaxed);
    stats.0[1].store(bytes, Ordering::Relaxed);
    // What the material allocators hold (vendored bevy_pbr `openhl_stats`): texture views in
    // bindless slab arrays keep their textures alive after the GpuImage is gone.
    if let Some(a) = allocators {
        let m = a.openhl_stats(&|id| live_views.contains(&id));
        stats.0[2].store(m.slabs as u64, Ordering::Relaxed);
        stats.0[3].store(m.live_materials as u64, Ordering::Relaxed);
        stats.0[4].store(m.slab_textures as u64, Ordering::Relaxed);
        stats.0[5].store(m.direct_groups as u64, Ordering::Relaxed);
        stats.0[6].store(m.stale_views as u64, Ordering::Relaxed);
        stats.0[7].store(m.stale_max_refs as u64, Ordering::Relaxed);
    }
}

/// One material type's retry queue length (render world).
fn retry_len<M: bevy::pbr::Material>(w: &World) -> Option<(usize, std::collections::HashSet<bevy::asset::UntypedAssetId>)>
where
    M::Data: PartialEq + Eq + std::hash::Hash + Clone,
{
    let q = w.get_resource::<bevy::render::erased_render_asset::PrepareNextFrameAssets<bevy::pbr::MeshMaterial3d<M>>>()?;
    Some((q.openhl_len(), q.openhl_ids().map(|id| id.untyped()).collect()))
}

/// The leak audit (see [`LeakAudit`]). Read-only over the render world, every 600 frames.
fn leak_audit(world: &World, mut frame: Local<u32>) {
    use std::any::TypeId;
    *frame = frame.wrapping_add(1);
    if !frame.is_multiple_of(600) {
        return;
    }
    let (Some(images), Some(allocators), Some(bindings), Some(out)) = (
        world.get_resource::<bevy::render::render_asset::RenderAssets<bevy::render::texture::GpuImage>>(),
        world.get_resource::<bevy::pbr::MaterialBindGroupAllocators>(),
        world.get_resource::<bevy::pbr::RenderMaterialBindings>(),
        world.get_resource::<LeakAudit>(),
    ) else {
        return;
    };
    let mut live: std::collections::HashSet<bevy::render::render_resource::TextureViewId> = images.iter().map(|(_, g)| g.texture_view.id()).collect();
    // Fallback images fill every unset texture field; they are not GpuImage render assets.
    if let Some(fb) = world.get_resource::<bevy::render::texture::FallbackImage>() {
        for g in [&fb.d1, &fb.d2, &fb.d2_array, &fb.cube, &fb.cube_array, &fb.d3] {
            live.insert(g.texture_view.id());
        }
    }
    let t0 = std::time::Instant::now();
    let audit = allocators.openhl_audit(bindings, &|id| live.contains(&id));
    let names: [(TypeId, &str, Option<(usize, std::collections::HashSet<bevy::asset::UntypedAssetId>)>); 8] = [
        (TypeId::of::<StandardMaterial>(), "standard", retry_len::<StandardMaterial>(world)),
        (TypeId::of::<crate::hlmaterial::layers::LayersMaterial>(), "layers", retry_len::<crate::hlmaterial::layers::LayersMaterial>(world)),
        (TypeId::of::<crate::hlmaterial::surfaces::SurfaceMaterial>(), "surface", retry_len::<crate::hlmaterial::surfaces::SurfaceMaterial>(world)),
        (TypeId::of::<crate::objects::wind::WindMaterial>(), "wind", retry_len::<crate::objects::wind::WindMaterial>(world)),
        (TypeId::of::<crate::terrain::grass::GrassMaterial>(), "grass", retry_len::<crate::terrain::grass::GrassMaterial>(world)),
        (TypeId::of::<crate::appearance::material::AvatarMaterial>(), "avatar", retry_len::<crate::appearance::material::AvatarMaterial>(world)),
        (TypeId::of::<crate::terrain::material::TerrainMaterial>(), "terrain", retry_len::<crate::terrain::material::TerrainMaterial>(world)),
        (TypeId::of::<crate::worldfx::WorldFxMaterial>(), "worldfx", retry_len::<crate::worldfx::WorldFxMaterial>(world)),
    ];
    let mut parts = vec![];
    for a in audit.iter().filter(|a| a.live_materials > 0) {
        let n = names.iter().find(|n| Some(n.0) == a.type_id);
        let name = n.map_or_else(|| format!("{:?}", a.type_id), |n| n.1.to_string());
        let (retry, in_retry) = match n.and_then(|n| n.2.as_ref()) {
            Some((len, ids)) => (len.to_string(), a.stale_examples.iter().filter(|id| ids.contains(id)).count()),
            None => ("?".into(), 0),
        };
        parts.push(format!(
            "{name}: {} mats ({} mapped) in {} slabs {:?}, {} views, {} stale (refs 1:{} 2-4:{} 5-64:{} more:{}), stale slots {} mapped / {} orphan, retry queue {retry} ({in_retry} of {} examples queued)",
            a.live_materials, a.mapped_materials, a.slabs, a.slab_classes, a.views, a.stale_views, a.stale_refs[0], a.stale_refs[1], a.stale_refs[2], a.stale_refs[3], a.stale_slots_mapped, a.stale_slots_orphan, a.stale_examples.len()
        ));
    }
    let img_q = world
        .get_resource::<bevy::render::render_asset::PrepareNextFrameAssets<bevy::render::texture::GpuImage>>()
        .map_or(0, |q| q.openhl_len());
    let rebound = bevy::pbr::OPENHL_REBOUND_TOTAL.load(std::sync::atomic::Ordering::Relaxed);
    let inplace = bevy::pbr::OPENHL_INPLACE.load(std::sync::atomic::Ordering::Relaxed);
    let sk: Vec<u64> = bevy::pbr::OPENHL_MATBG_SKIPS.iter().map(|a| a.load(std::sync::atomic::Ordering::Relaxed)).collect();
    // Baseline frame-time pass: material modifications that kept their key (`OPENHL_MAT_KEYCHECK=1`).
    let keyskip = bevy::pbr::OPENHL_KEYCHECK_SKIPPED.load(std::sync::atomic::Ordering::Relaxed);
    let line = format!("GpuImage upload queue {img_q}; materials rebound to a new slot so far {rebound}, updated in place {inplace}, modified with an unchanged key so far {keyskip}; material draws skipped so far (no instance / allocator / prepared / slab / bind group) {sk:?}; audit {:.1} ms | {}", t0.elapsed().as_secs_f64() * 1e3, parts.join(" | "));
    if let Ok(mut s) = out.0.lock() {
        *s = line;
    }
}

/// Live asset counts, logged with the VRAM line so a long session shows what accumulates
/// (perf-1 `ab_hall`: frame time degrading for minutes at a steady entity count).
#[derive(bevy::ecs::system::SystemParam)]
pub struct AssetCounts<'w> {
    images: Res<'w, Assets<Image>>,
    meshes: Res<'w, Assets<Mesh>>,
    standard: Res<'w, Assets<StandardMaterial>>,
    avatar: Option<Res<'w, Assets<crate::appearance::material::AvatarMaterial>>>,
    surfaces: Option<Res<'w, Assets<crate::hlmaterial::surfaces::SurfaceMaterial>>>,
}

impl AssetCounts<'_> {
    fn describe(&self) -> String {
        format!(
            "images {}, meshes {}, standard materials {}, avatar materials {}, surface materials {}",
            self.images.len(),
            self.meshes.len(),
            self.standard.len(),
            self.avatar.as_ref().map_or(0, |a| a.len()),
            self.surfaces.as_ref().map_or(0, |a| a.len())
        )
    }
}

/// Device-local memory of the adapter (largest device-local heap), Vulkan only.
fn device_local_mib(adapter: &RenderAdapter) -> Option<f32> {
    #[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios")))]
    {
        // SAFETY: read-only queries on the live adapter's own instance and physical device.
        let hal = unsafe { adapter.0.as_hal::<wgpu::hal::api::Vulkan>() }?;
        let props = unsafe { hal.shared_instance().raw_instance().get_physical_device_memory_properties(hal.raw_physical_device()) };
        let n = props.memory_heap_count as usize;
        // VK_MEMORY_HEAP_DEVICE_LOCAL_BIT = 1.
        let best = props.memory_heaps[..n.min(props.memory_heaps.len())].iter().filter(|h| h.flags.as_raw() & 1 != 0).map(|h| h.size).max()?;
        Some(best as f32 / MIB as f32)
    }
    #[cfg(any(target_arch = "wasm32", target_os = "macos", target_os = "ios"))]
    {
        let _ = adapter;
        None
    }
}

/// The driver's budget for the device-local heap and this process's usage of it (MiB), from
/// `VK_EXT_memory_budget` (wgpu-hal enables it when supported). The budget already subtracts what
/// other processes hold (the desktop, a browser, a second client), which our own allocator report
/// cannot see: wpA-1 died with "Out of Memory" at 6.8 of 8 GB by our count.
///
/// Vulkan only, and only when it is safe to ask: wgpu's own cached view of the physical device
/// must list the extension, and both the instance and the device must be Vulkan ≥ 1.1 (the core
/// `vkGetPhysicalDeviceMemoryProperties2` entry point). On DX12 / Metal / GL `as_hal::<Vulkan>`
/// is `None` and this returns `None`: the guard then falls back to its own accounting (85 % of
/// the card by our allocator's report), never to a guessed driver budget.
fn driver_budget_mib(adapter: &RenderAdapter) -> Option<(f32, f32)> {
    #[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios")))]
    {
        use ash::vk;
        // SAFETY: read-only queries on the live adapter's own instance and physical device.
        let hal = unsafe { adapter.0.as_hal::<wgpu::hal::api::Vulkan>() }?;
        let caps = hal.physical_device_capabilities();
        let v11 = vk::API_VERSION_1_1;
        if !caps.supports_extension(vk::EXT_MEMORY_BUDGET_NAME) || caps.properties().api_version < v11 || hal.shared_instance().instance_api_version() < v11 {
            return None;
        }
        let inst = hal.shared_instance().raw_instance();
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
        unsafe { inst.get_physical_device_memory_properties2(hal.raw_physical_device(), &mut props) };
        let mp = props.memory_properties;
        let n = (mp.memory_heap_count as usize).min(mp.memory_heaps.len());
        let i = (0..n).filter(|&i| mp.memory_heaps[i].flags.as_raw() & 1 != 0).max_by_key(|&i| mp.memory_heaps[i].size)?;
        // A budget above the heap itself is a driver quirk, not room: clamp it.
        let (b, u) = (budget.heap_budget[i].min(mp.memory_heaps[i].size), budget.heap_usage[i]);
        // rc176 tester knob `OPENHL_VRAM_DRIVER_BUDGET_MIB=<n>`: the driver's budget reads at most n
        // MiB (a desktop that holds more VRAM: the owner's 8 GB card gave us ~6.6 GB).
        static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let b = CAP.get_or_init(|| std::env::var("OPENHL_VRAM_DRIVER_BUDGET_MIB").ok().and_then(|v| v.parse::<u64>().ok())).map_or(b, |c| b.min(c * MIB));
        (b > 0).then(|| (u as f32 / MIB as f32, b as f32 / MIB as f32))
    }
    #[cfg(any(target_arch = "wasm32", target_os = "macos", target_os = "ios"))]
    {
        let _ = adapter;
        None
    }
}

/// Our live budget (MiB): 85 % of the card by our own allocator count, capped by the driver's
/// budget (other processes included) minus [`DRIVER_HEADROOM_MIB`] when the backend reports one.
/// `usage` is the process's whole heap use as the driver counts it, so the cap is expressed in our
/// allocator's units: `used + (budget − headroom − usage)`.
pub fn live_budget(total: f32, used: Option<f32>, driver: Option<(f32, f32)>) -> f32 {
    let own = total * BUDGET_FRACTION;
    match (driver, used) {
        (Some((usage, budget)), Some(used)) => own.min(used + (budget - DRIVER_HEADROOM_MIB - usage)),
        _ => own,
    }
}

/// The driver's (usage, budget) at or above [`PAGING_FRACTION`]: WDDM starts evicting.
pub fn near_paging((usage, budget): (f32, f32)) -> bool {
    budget > 0.0 && usage >= budget * PAGING_FRACTION
}

/// One more [`POOL_STEP_MIB`] of textures would still leave the driver's usage under
/// [`PAGING_FRACTION`] of its budget with a step to spare (≤ ~89 % on an 8 GB card).
pub fn may_grow((usage, budget): (f32, f32)) -> bool {
    budget <= 0.0 || usage + 2.0 * POOL_STEP_MIB < budget * PAGING_FRACTION
}

/// P05 (render-77: driver 6431 of 6925 MiB late in the central hall, texture pool already at its
/// floor): over the live budget or near paging, warm tiers are dropped first (at most every
/// [`WARM_DROP_COOLDOWN_S`]; their memory is released over the next frames, so the pool cut waits
/// one poll). `OPENHL_VRAM_WARM_DROP=0` = off.
pub fn warm_drop_due(used: f32, budget: f32, driver: Option<(f32, f32)>, warm: usize, since_last: f32) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var("OPENHL_VRAM_WARM_DROP").map_or(true, |v| v != "0"));
    on && warm > 0 && since_last >= WARM_DROP_COOLDOWN_S && (used > budget || driver.is_some_and(near_paging))
}

/// Between single warm-tier drops (one per guard tick; was all of them every 10 s).
const WARM_DROP_COOLDOWN_S: f32 = 2.0;

/// Warm tiers holding less than this (own mesh bytes, all together) are not worth a drop.
const WARM_DROP_MIN_MIB: f32 = 100.0;

fn mib(b: u64) -> f64 {
    b as f64 / MIB as f64
}

/// Main-world mesh bytes (vertices + u32 indices; 0 for render-only meshes).
fn mesh_bytes(m: &Mesh) -> u64 {
    if m.try_contains_attribute(Mesh::ATTRIBUTE_POSITION).is_err() {
        return 0;
    }
    m.count_vertices() as u64 * m.get_vertex_size() + m.indices().map_or(0, |i| i.len() as u64 * 4)
}

/// Which warm tier the guard drops (index into `bytes`, each tier's own mesh bytes): the
/// biggest, when they hold at least `min_mib` together; None = keep them all.
pub fn pick_warm_drop(bytes: &[u64], min_mib: f32) -> Option<usize> {
    let total: u64 = bytes.iter().sum();
    if (total as f32 / MIB as f32) < min_mib {
        return None;
    }
    bytes.iter().enumerate().max_by_key(|(_, b)| **b).map(|(i, _)| i)
}

/// Driver usage / budget at which the OS has been seen paging us (render-46: 97 %, atmos-4: 98 %,
/// ui-6 S3: 94 %).
const PAGING_FRACTION: f32 = 0.93;

/// Headroom kept under the driver's budget: one mesh-slab resize (old + 1.5× new, at most
/// ~320 MiB with 128 MiB slabs) plus shadow / render-target reallocation.
const DRIVER_HEADROOM_MIB: f32 = 640.0;

/// Card-sized texture pool cap (see the module docs).
pub fn pool_cap(total_mib: f32, base_pool: f32) -> f32 {
    base_pool.min(total_mib * POOL_FRACTION).max(POOL_FLOOR_MIB)
}

/// Content-pack textures on the GPU (bytes, mips included; `packs::world` keeps it), beside
/// [`GpuImageStats`].
pub static PACK_TEXTURE_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Content-pack mesh memory (bytes).
pub static PACK_MESH_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The content-pack texture budget (docs/design/content-packs.md §6): min(512 MiB, 15 % of the
/// card-sized pool cap); under driver pressure (usage past [`PAGING_FRACTION`] of its budget) it
/// halves, down to 64 MiB, so pack content degrades before the HL texture pool is cut.
pub fn pack_texture_budget_mib(base_pool_mib: f32) -> f32 {
    let budget = DRIVER_BUDGET_MIB.load(std::sync::atomic::Ordering::Relaxed) as f32;
    let used = DRIVER_USED_MIB.load(std::sync::atomic::Ordering::Relaxed) as f32;
    let cap = if budget > 0.0 { pool_cap(budget, base_pool_mib) } else { base_pool_mib.max(POOL_FLOOR_MIB) };
    let full = (cap * 0.15).min(512.0);
    if budget > 0.0 && used > budget * PAGING_FRACTION { (full * 0.5).max(64.0) } else { full }
}

/// The driver's view at the last guard poll (MiB, 0 = unknown), for the watchdogs on other
/// threads (`transit::watchdog`'s stall lines, `safety`'s stall verdict): a frame that stops while
/// the driver has us over its budget is the OS paging VRAM, not a hang.
pub static DRIVER_USED_MIB: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static DRIVER_BUDGET_MIB: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn publish_driver_view(driver: Option<(f32, f32)>) {
    let (u, b) = driver.map_or((0, 0), |(u, b)| (u.max(0.0) as u32, b.max(0.0) as u32));
    DRIVER_USED_MIB.store(u, Ordering::Relaxed);
    DRIVER_BUDGET_MIB.store(b, Ordering::Relaxed);
}

/// (usage, budget) in MiB from the last poll; None before the first poll or without a budget.
pub fn driver_view() -> Option<(f32, f32)> {
    let (u, b) = (DRIVER_USED_MIB.load(Ordering::Relaxed), DRIVER_BUDGET_MIB.load(Ordering::Relaxed));
    (b > 0).then(|| (u as f32, b as f32))
}

/// The OS is paging (or about to page) this process's VRAM by the driver's last report.
pub fn driver_paging() -> bool {
    driver_view().is_some_and(near_paging)
}

/// One phrase for the logs: "7160/6804 MiB (OVER the OS budget: paging)".
pub fn driver_view_text() -> String {
    view_text(driver_view())
}

fn view_text(view: Option<(f32, f32)>) -> String {
    match view {
        None => "n/a".to_string(),
        Some((u, b)) if u >= b => format!("{u:.0}/{b:.0} MiB (OVER the OS budget: paging)"),
        Some(d @ (u, b)) if near_paging(d) => format!("{u:.0}/{b:.0} MiB (near paging)"),
        Some((u, b)) => format!("{u:.0}/{b:.0} MiB"),
    }
}

/// render-132 TOUR (RC23; a warm home, 8 min of touring, then the Viaduct at 15:00): after the
/// Grand Staircase load the driver read 7710 of a 6804 MiB budget, the pool cut 1335 → 1000 MiB
/// freed nothing (held: "the hardware governor takes over") and the governor never sampled (a
/// capture window is never visible). From then on, every 10-13 s the render thread blocked ~4 s
/// inside `Prepare` (the driver pages VRAM and allocating threads wait), and at the Viaduct one
/// block lasted 19 s (a batch set got a new instance buffer and 1117 work-item buffers regrew
/// under a driver still at 7160/6804): the safety watchdog closed the game at 20 s. Of the
/// 1569 MiB of tier meshes, 858 sat in detail tiers more than 150 m from the camera.
///
/// This is the lever the pool cut lacks: while the driver has us over its budget, or within
/// [`PAGING_FRACTION`] of it with the pool lever spent, the streamer treats far detail tiers as it
/// does indoors (`world::stream::interior_far_drop`: detail tiers beyond 150 m release to their
/// proxies, and come back when the player gets within 80 % of that distance of them), which frees
/// mesh slabs, materials and textures. It holds for at least
/// [`FAR_SHED_MIN_ON_S`] and until the driver has had [`FAR_SHED_EXIT_MARGIN_MIB`] of room for
/// [`FAR_SHED_EXIT_CALM_S`], so the returning tiers (hundreds of MiB) cannot push it straight
/// back over. `OPENHL_VRAM_FAR_SHED=0` = off.
pub static FAR_TIER_SHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The streamer's read of the shed (see [`FAR_TIER_SHED`]). 1.0.9: system memory running short
/// (`hw::memory::Stage::Ease` and up) asks for the same release: a far detail tier's entities,
/// materials, colliders and level data are main memory too.
pub fn far_tier_shed() -> bool {
    FAR_TIER_SHED.load(Ordering::Relaxed) || crate::hw::memory::stage() >= crate::hw::memory::Stage::Ease
}

fn far_shed_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_FAR_SHED").map_or(true, |v| v != "0"))
}

/// Tester knob: `OPENHL_VRAM_FAR_SHED=force` keeps the shed on from the first poll, whatever the
/// driver says (a live check of the streamer's side without a card at its budget).
fn far_shed_forced() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_FAR_SHED").is_ok_and(|v| v == "force"))
}

/// Room under the driver's budget before the shed ends under the old rule (`OPENHL_VRAM_SHED_EXIT=driver`):
/// two resizes' worth of the *driver's* usage under the *driver's* budget.
pub const FAR_SHED_EXIT_MARGIN_MIB: f32 = 2.0 * DRIVER_HEADROOM_MIB;
/// The shed holds at least this long once on (a tier release takes a few polls to show).
pub const FAR_SHED_MIN_ON_S: f32 = 30.0;
/// Usage must stay under the exit line this long before the shed ends.
pub const FAR_SHED_EXIT_CALM_S: f32 = 15.0;

/// RC28b (docs/design/hl-pipeline-parity.md §4.1; owner session 2026-10-13 16:55): the shed came on
/// at 17:02 and never went off in 11 minutes. Its exit line was the driver's usage at or under the
/// driver's budget minus 1280 MiB: with ~1 GB of that budget held by other processes (Chrome, the
/// desktop) the line sat at ~5.3 GB of driver usage on an 8 GB card, under the client's own resident
/// floor (mesh slabs 2.3 GB + 1.3 GB of textures outside the pool + the HL-floor pool), so no amount
/// of shedding reached it. Meanwhile the texture pool grew 500 → 1256 MiB inside the shed and ate
/// the very room the exit needed.
///
/// The exit is now hysteresis on *our* reserved use against the live budget (≤ 85 % of the card,
/// ≤ the driver's budget minus one resize of headroom): the shed ends once our use has been under
/// `budget − `[`far_shed_exit_margin`] for [`FAR_SHED_EXIT_CALM_S`]. The margin is sized from the
/// card ([`FAR_SHED_EXIT_FRACTION`]: one 128 MiB slab resize's transient on 8 GB), not a fixed
/// 1280 MiB. Two more rules keep it from flapping and keep the restore order right:
/// - while the shed is on, the texture pool may not grow above HL's floor ([`lever_ceiling`]): the
///   far tiers (whole buildings, far foliage) come back before the pool regrows;
/// - after the shed ends, the near-paging rule may not re-enter it for [`FAR_SHED_MIN_OFF_S`], and
///   never while the far-mesh lever still has candidates (RC26 §10b order: warm tiers → far meshes
///   → pool → shed); a hard overrun (driver usage ≥ its budget) always may.
///
/// `OPENHL_VRAM_SHED_EXIT=driver` = the old exit line (A/B).
const FAR_SHED_EXIT_FRACTION: f32 = 0.04;
/// The exit margin never goes under two pool steps (small cards).
pub const FAR_SHED_EXIT_MIN_MIB: f32 = 2.0 * POOL_STEP_MIB;
/// After the shed ends, the near-paging rule may not re-enter it for this long.
pub const FAR_SHED_MIN_OFF_S: f32 = 60.0;

/// Room (MiB) our use must have under the live budget before the shed ends, for a card of
/// `total_mib` (8017 MiB → 321).
pub fn far_shed_exit_margin(total_mib: f32) -> f32 {
    (total_mib * FAR_SHED_EXIT_FRACTION).max(FAR_SHED_EXIT_MIN_MIB)
}

/// `OPENHL_VRAM_SHED_EXIT=driver`: the old exit line (driver usage ≤ driver budget − 1280 MiB).
fn shed_exit_on_driver() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_VRAM_SHED_EXIT").is_ok_and(|v| v == "driver"))
}

/// One guard poll of the shed's hysteresis (pure). `on` is the current state, `driver` the
/// (usage, budget) in MiB, `levers_spent` whether the texture pool lever is at its floor or held
/// *and* the far-mesh lever has nothing left to evict, `on_for_s` how long the shed has been on,
/// `under_exit_for_s` how long our use has been under the exit line (0 when it is not), `off_for_s`
/// how long the shed has been off. No driver budget (DX12 / Metal) = never on: there is no
/// evidence of paging to act on.
pub fn far_shed_next(on: bool, driver: Option<(f32, f32)>, levers_spent: bool, on_for_s: f32, under_exit_for_s: f32, off_for_s: f32) -> bool {
    let Some((usage, budget)) = driver.filter(|(_, b)| *b > 0.0) else { return false };
    if on {
        !(on_for_s >= FAR_SHED_MIN_ON_S && under_exit_for_s >= FAR_SHED_EXIT_CALM_S)
    } else {
        usage >= budget || (near_paging((usage, budget)) && levers_spent && off_for_s >= FAR_SHED_MIN_OFF_S)
    }
}

/// The texture pool's growth ceiling (MiB) while a far-geometry lever is engaged (pure; never
/// below the current `pool`, so this only ever withholds growth). Restore order is last-out,
/// first-back:
/// - the far-tier shed is on: the pool may grow only up to HL's floor ([`POOL_FLOOR_MIB`]; a
///   below-floor `paging_cut` still recovers) until the far tiers are back;
/// - far mesh eviction is on: the pool may grow only while our use plus the evicted meshes (they
///   return when pressure ends) plus a step still fits under the budget with
///   [`GROW_MARGIN_MIB`] to spare, i.e. only while growth cannot stop the eviction from ending.
/// `OPENHL_POOL_LEVER_CEILING=0` = off (old rule: the pool regrows whenever use is under the budget).
pub fn lever_ceiling(pool: f32, shed: bool, evicting: bool, used: f32, evicted_mib: f32, budget: f32) -> f32 {
    if !lever_ceiling_enabled() {
        return f32::INFINITY;
    }
    let mut c = f32::INFINITY;
    if shed {
        c = c.min(POOL_FLOOR_MIB);
    }
    if evicting && used + evicted_mib + POOL_STEP_MIB + GROW_MARGIN_MIB > budget {
        c = c.min(pool);
    }
    c.max(pool)
}

fn lever_ceiling_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_POOL_LEVER_CEILING").map_or(true, |v| v != "0"))
}

/// UE's pool semantics (`r.Streaming.PoolSize` is the budget for *all* textures: the streamer's
/// budget is the pool minus the non-streaming textures): the pool's growth ceiling so that the
/// streamed chains plus the textures outside the streamer (avatar / NPC textures, terrain layer
/// arrays, UI, map targets: 558 → 1408 MiB over the owner's session as 70 remotes arrived) stay
/// within the card-sized cap. `gpu_tex_mib` is the render world's GpuImage bytes, `committed`
/// the streamer's; the difference is the non-streaming share. Pure; never below `pool` (growth
/// only: cuts stay pressure-driven), never below HL's floor. `OPENHL_POOL_COUNTS_ALL_TEXTURES=0`
/// = off (the pool counts streamed textures only, as before).
pub fn texture_total_ceiling(pool: f32, committed: f32, gpu_tex_mib: f32, cap: f32) -> f32 {
    if !pool_counts_all_textures() || gpu_tex_mib <= 0.0 {
        return f32::INFINITY;
    }
    let outside = (gpu_tex_mib - committed).max(0.0);
    (cap - outside).max(POOL_FLOOR_MIB).max(pool)
}

fn pool_counts_all_textures() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_POOL_COUNTS_ALL_TEXTURES").map_or(true, |v| v != "0"))
}

/// Brackets Bevy's `PrepareResources` .. `PrepareResourcesFlush` sets on the render thread (the
/// stall watchdog's "prepare: resources": shadow / render-target allocation, batching, instance
/// and work-item buffer growth, the buffer flush). render-132 TOUR's 19 s block was "somewhere
/// in there"; now a prepare longer than `OPENHL_PREPARE_SLOW_MS` (default 250) logs how the mesh
/// instance input, the phases' data buffers and the work-item buffers changed in that frame
/// (growth = a GPU allocation, which is where a paging driver blocks) and the driver's view.
/// At most one line per 2 s. Nothing of ours runs inside the bracket, so the probe cannot make
/// the frame longer; the two reads are a handful of integers.
#[derive(Resource, Default)]
struct PrepareWatch {
    t0: Option<std::time::Instant>,
    before: (usize, usize, usize),
    last_log: Option<std::time::Instant>,
    slow: u32,
    worst_ms: f32,
}

type InstanceBuffers<'w> = Option<Res<'w, bevy::render::batching::gpu_preprocessing::BatchedInstanceBuffers<bevy::pbr::MeshUniform, bevy::pbr::MeshInputUniform>>>;

/// (mesh instance input entries, phase data-buffer entries over all phases, work-item buffers).
fn instance_counts(b: &InstanceBuffers) -> (usize, usize, usize) {
    b.as_deref().map_or((0, 0, 0), |b| {
        (
            b.current_input_buffer.len(),
            b.phase_instance_buffers.values().map(|p| p.data_buffer.len()).sum(),
            b.phase_instance_buffers.values().map(|p| p.work_item_buffers.len()).sum(),
        )
    })
}

fn prepare_slow_ms() -> f32 {
    static V: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_PREPARE_SLOW_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(250.0))
}

fn prepare_watch_start(mut w: ResMut<PrepareWatch>, bufs: InstanceBuffers) {
    w.before = instance_counts(&bufs);
    w.t0 = Some(std::time::Instant::now());
}

/// The last prepare's length (ms, whole) for the stall lines: a render thread that keeps
/// finishing prepares is slow, not hung.
pub static PREPARE_LAST_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn prepare_watch_end(mut w: ResMut<PrepareWatch>, bufs: InstanceBuffers) {
    let Some(t0) = w.t0.take() else { return };
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    PREPARE_LAST_MS.store(ms as u32, Ordering::Relaxed);
    if ms < prepare_slow_ms() {
        return;
    }
    w.slow += 1;
    w.worst_ms = w.worst_ms.max(ms);
    if w.last_log.is_some_and(|t| t.elapsed().as_secs_f32() < 2.0) {
        return;
    }
    w.last_log = Some(std::time::Instant::now());
    let (a, b) = (w.before, instance_counts(&bufs));
    let delta = |x: usize, y: usize| if y > x { format!("{x} -> {y} (grew: GPU allocation)") } else if y < x { format!("{x} -> {y}") } else { format!("{y}") };
    warn!(
        "render: prepare resources took {ms:.0} ms ({} slow prepares so far, worst {:.0} ms) | mesh instance input {} entries | phase data buffers {} entries | work-item buffers {} | driver {} | far-tier shed {}",
        w.slow,
        w.worst_ms,
        delta(a.0, b.0),
        delta(a.1, b.1),
        delta(a.2, b.2),
        driver_view_text(),
        if far_tier_shed() { "ON" } else { "off" }
    );
}

fn guard(
    time: Res<Time<Real>>,
    mut st: ResMut<VramState>,
    adapter: Option<Res<RenderAdapter>>,
    device: Option<Res<RenderDevice>>,
    stats: Res<MeshSlabStats>,
    assets: AssetCounts,
    #[cfg(not(target_arch = "wasm32"))] ts: Option<ResMut<crate::texstream::TexStreamSettings>>,
    #[cfg(not(target_arch = "wasm32"))] committed: Option<Res<crate::texstream::TexStream>>,
    mut tiers: Option<ResMut<crate::world::tier::Tiers>>,
    mut last_warm_drop: Local<f32>,
    meshes: Option<Res<Assets<Mesh>>>,
    mut last_kept_log: Local<f32>,
    // RC26 §10b: far mesh eviction before the texture pool is cut (see `meshevict`).
    mut mesh_evict: Local<super::meshevict::Governor>,
    world: Option<Res<crate::world::stream::WorldStream>>,
    // RC28b: the render world's GpuImage bytes (every 120 frames): textures outside the pool.
    gpu_images: Option<Res<GpuImageStats>>,
) {
    let now = time.elapsed_secs();
    if st.total_mib.is_none() && st.last_poll == 0.0 {
        st.total_mib = adapter.as_deref().and_then(device_local_mib);
        st.total_mib = std::env::var("OPENHL_VRAM_MIB").ok().and_then(|v| v.parse().ok()).or(st.total_mib);
        let backend = adapter.as_deref().map_or("?".to_string(), |a| format!("{:?}", a.get_info().backend));
        let source = match (st.total_mib, adapter.as_deref().and_then(driver_budget_mib)) {
            (None, _) => "none (card size unknown on this backend: static texture pool, no live budget; OPENHL_VRAM_MIB sets it)".to_string(),
            (Some(_), Some((u, b))) => format!("allocator report, capped by the driver budget (VK_EXT_memory_budget: {u:.0}/{b:.0} MiB)"),
            (Some(_), None) => "allocator report only (no driver budget on this backend)".to_string(),
        };
        info!("vram: device-local memory {} on {backend}; budget source: {source}", st.total_mib.map_or("unknown".to_string(), |t| format!("{t:.0} MiB")));
    }
    if now - st.last_poll < 2.0 {
        return;
    }
    st.last_poll = now;
    let report = device.as_ref().and_then(|d| d.wgpu_device().generate_allocator_report());
    st.allocated_mib = report.as_ref().map(|r| r.total_allocated_bytes as f32 / MIB as f32);
    st.used_mib = report.as_ref().map(|r| if measure_reserved() { r.total_reserved_bytes } else { r.total_allocated_bytes } as f32 / MIB as f32);
    st.split = report.as_ref().map(alloc_split);
    if let Some(s) = st.split
        && (now - st.last_split_log >= 10.0 || now < st.split_burst_until)
    {
        st.last_split_log = now;
        let reserved = report.as_ref().map_or(0.0, |r| r.total_reserved_bytes as f32 / MIB as f32);
        info!("{}", split_line(&s, adapter.as_deref().and_then(driver_budget_mib), reserved));
    }
    let slabs = (stats.0.0.load(Ordering::Relaxed) as f32 / MIB as f32, stats.0.1.load(Ordering::Relaxed));
    if st.total_mib.is_none() && now - st.last_log >= 10.0 {
        st.last_log = now;
        info!("vram: {} MiB in use; mesh slabs {:.0} MiB in {} | assets: {}", st.used_mib.map_or("?".into(), |u| format!("{u:.0}")), slabs.0, slabs.1, assets.describe());
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let (Some(mut ts), Some(total)) = (ts, st.total_mib) {
        let base = *st.base_pool.get_or_insert(ts.pool_mib);
        if st.cap == 0.0 {
            st.cap = pool_cap(total, base);
            if (ts.pool_mib - st.cap).abs() > 1.0 {
                info!("vram: texture pool {:.0} → {:.0} MiB (37.5 % of {:.0} MiB, HL LimitPoolSizeToVRAM)", ts.pool_mib, st.cap, total);
                ts.pool_mib = st.cap;
            }
            // L4: start at the soft floor and ramp up (see `pool_ramp`).
            let start = soft_floor(st.cap);
            if pool_ramp() && ts.pool_mib > start + 1.0 && !std::env::var("OPENHL_VRAM_GUARD").is_ok_and(|v| v == "0") {
                info!("vram: texture pool starts at {start:.0} MiB and ramps toward the {:.0} MiB cap once the driver budget is steady for {RAMP_STABLE_S:.0} s (L4; OPENHL_POOL_RAMP=0 = start at the cap)", st.cap);
                ts.pool_mib = start;
            }
            st.calm_since = now;
            st.last_grow = now;
        }
        // The driver's view (other processes included) caps ours: keep our use under its budget
        // minus a resize's headroom (see `live_budget`).
        let driver = adapter.as_deref().and_then(driver_budget_mib);
        st.driver_used_mib = driver.map(|d| d.0);
        st.driver_budget_mib = driver.map(|d| d.1);
        publish_driver_view(driver);
        if st.pool_cut_stalled && now >= st.cut_hold_until {
            st.pool_cut_stalled = false;
        }
        let budget = std::env::var("OPENHL_VRAM_BUDGET_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| live_budget(total, st.used_mib, driver));
        let live = !std::env::var("OPENHL_VRAM_GUARD").is_ok_and(|v| v == "0");
        // L4 calm clock: the driver budget moving (other processes) restarts it.
        if let Some((_, b)) = driver {
            if st.last_driver_budget.is_some_and(|l| (l - b).abs() > RAMP_BUDGET_JITTER_MIB) {
                st.calm_since = now;
            }
            st.last_driver_budget = Some(b);
        }
        if live && let Some(used) = st.used_mib {
            let mut own = std::env::var("OPENHL_VRAM_BUDGET_MIB").ok().and_then(|v| v.parse().ok()).unwrap_or(total * BUDGET_FRACTION).max(budget);
            // The OS is about to page us (render-46: 97 % of the driver budget, `surface
            // acquire` 20–65 ms/frame for minutes): the driver budget is a hard limit then, and
            // the pool may give back down to HL's 1000 MiB floor, not only to the soft floor.
            if driver.is_some_and(near_paging) {
                own = own.min(budget);
            }
            let committed = committed.map_or(ts.pool_mib, |c| c.stats.committed_bytes as f32 / MIB as f32);
            // RC28b: the render world's texture bytes (0 = not sampled yet); minus `committed` =
            // the textures outside the streamer's pool.
            let gpu_tex_mib = gpu_images.as_ref().map_or(0.0, |g| g.0[1].load(Ordering::Relaxed) as f32 / MIB as f32);
            st.outside_pool_mib = (gpu_tex_mib > 0.0).then_some((gpu_tex_mib - committed).max(0.0));
            // P05: the warm tier LRU (meshes, materials, textures of tiers already left; nothing
            // on screen) goes before any visible texture quality.
            let warm_n = tiers.as_ref().map_or(0, |t| t.warm_keys().count());
            if used > budget || driver.is_some_and(near_paging) {
                st.calm_since = now;
            }
            // render-132: the far-tier shed (see `FAR_TIER_SHED`): the OS is paging us and the pool
            // lever is spent, so far detail tiers release to proxies until there is room again.
            if far_shed_enabled() {
                let pool_spent = ts.pool_mib <= POOL_FLOOR_MIB + 1.0 || st.pool_cut_stalled;
                // RC28b: the shed is the last lever: the far-mesh lever must be spent too (no
                // candidates left while its pressure is on).
                let mesh_lever_spent = !super::meshevict::pressure() || super::meshevict::CANDIDATES.load(Ordering::Relaxed) == 0;
                let levers_spent = pool_spent && mesh_lever_spent;
                // RC28b: the exit line is our use under the live budget (see `far_shed_exit_margin`);
                // `OPENHL_VRAM_SHED_EXIT=driver` keeps the old driver-usage line.
                let under_exit = if shed_exit_on_driver() {
                    driver.is_some_and(|(u, b)| u <= b - FAR_SHED_EXIT_MARGIN_MIB)
                } else {
                    driver.is_some() && used <= budget - far_shed_exit_margin(total)
                };
                let under_for = if under_exit { now - *st.far_shed_under_since.get_or_insert(now) } else { st.far_shed_under_since = None; 0.0 };
                let (on_for, off_for) = if st.far_shed { (now - st.far_shed_changed, 0.0) } else { (0.0, now - st.far_shed_changed) };
                let on = far_shed_forced() || far_shed_next(st.far_shed, driver, levers_spent, on_for, under_for, off_for);
                if on != st.far_shed {
                    let held_s = now - st.far_shed_changed;
                    st.far_shed = on;
                    st.far_shed_changed = now;
                    FAR_TIER_SHED.store(on, Ordering::Relaxed);
                    let d = driver.map_or("n/a".into(), |(u, b)| format!("{u:.0}/{b:.0} MiB ({:.0} %)", u / b * 100.0));
                    let exit_line = if shed_exit_on_driver() {
                        format!("the driver has {FAR_SHED_EXIT_MARGIN_MIB:.0} MiB of room")
                    } else {
                        format!("our use is {:.0} MiB under the live budget ({budget:.0}; now {used:.0})", far_shed_exit_margin(total))
                    };
                    if on {
                        warn!(
                            "vram: far-tier shed ON{}: driver {d}, texture pool {:.0} MiB{}: the OS pages VRAM past its budget and render Prepare then blocks for seconds, so detail tiers beyond the stream's far distance (OPENHL_INTERIOR_FAR_M, 150 m) release to proxies until {exit_line} for {FAR_SHED_EXIT_CALM_S:.0} s; the pool holds at HL's floor meanwhile (OPENHL_VRAM_FAR_SHED=0 = off)",
                            if far_shed_forced() { " (forced: OPENHL_VRAM_FAR_SHED=force)" } else { "" },
                            ts.pool_mib,
                            if st.pool_cut_stalled { " (held: its cuts freed nothing)" } else if pool_spent { " (at HL's floor)" } else { "" }
                        );
                    } else {
                        info!("vram: far-tier shed OFF after {held_s:.0} s: {exit_line} for {FAR_SHED_EXIT_CALM_S:.0} s; far detail tiers return (the near-paging rule may not re-enter for {FAR_SHED_MIN_OFF_S:.0} s)");
                    }
                    st.last_log = now;
                }
            }
            // RC26 §10b: under pressure far LOD0/LOD1 meshes evict (tier `lod0_residency`) before
            // the texture pool is cut; `defer_cut` holds pool cuts while they still can.
            let hard = used > total * BUDGET_FRACTION || driver.is_some_and(|(u, b)| b > 0.0 && u >= b);
            let defer_cut = mesh_evict.poll(now, used, budget, hard, driver.is_some_and(near_paging), world.as_ref().is_none_or(|w| w.initial_ready));
            // `OPENHL_GUARD_WARM_DROP=0` (render lead v22 diagnostic, render-108): the guard never
            // drops the warm LRU (render-105/106/107: the hall step began at its second drop).
            if guard_warm_drop()
                && warm_drop_due(used, budget, driver, warm_n, now - *last_warm_drop)
                && let Some(t) = tiers.as_mut()
            {
                // Render lead v22 (render-105/106/107: the hall's slow state began at a drop of all
                // 6 warm tiers that freed ~2k meshes / materials but ~10 MiB of VRAM): estimate what
                // each warm tier alone holds (its mesh bytes not shared with a loaded tier), skip
                // the drop below WARM_DROP_MIN_MIB in all, else drop the biggest ONE per guard tick.
                let active = t.active_mesh_ids();
                let sizes: Vec<(crate::world::tier::TierKey, u64)> = t
                    .warm_mesh_sets()
                    .into_iter()
                    .map(|(k, set)| {
                        let bytes = meshes.as_deref().map_or(0, |m| set.iter().filter(|i| !active.contains(*i)).filter_map(|i| m.get(*i)).map(mesh_bytes).sum());
                        (k, bytes)
                    })
                    .collect();
                *last_warm_drop = now;
                match pick_warm_drop(&sizes.iter().map(|s| s.1).collect::<Vec<_>>(), WARM_DROP_MIN_MIB) {
                    Some(i) => {
                        let (key, bytes) = &sizes[i];
                        t.drop_warm_key(key);
                        warn!(
                            "vram: {used:.0} of {total:.0} MiB in use (budget {budget:.0}, driver {}): dropped warm tier {key} (~{:.0} MiB of its own meshes; {} warm left, ~{:.0} MiB in all) before cutting the texture pool ({:.0} MiB)",
                            driver.map_or("n/a".into(), |(u, b)| format!("{u:.0}/{b:.0}")),
                            mib(*bytes),
                            sizes.len() - 1,
                            mib(sizes.iter().map(|s| s.1).sum()),
                            ts.pool_mib
                        );
                        st.last_log = now;
                        return;
                    }
                    None if now - *last_kept_log >= 60.0 => {
                        *last_kept_log = now;
                        info!(
                            "vram: {used:.0} of {total:.0} MiB in use (budget {budget:.0}): kept {} warm tiers (~{:.0} MiB of their own meshes, under {WARM_DROP_MIN_MIB:.0}; dropping them frees too little)",
                            sizes.len(),
                            mib(sizes.iter().map(|s| s.1).sum())
                        );
                    }
                    None => {}
                }
            }
            // Judge the last cut once texstream has drained to it (see `cut_effective`).
            if let Some((at, used_before, from, to)) = st.last_cut
                && committed <= ts.pool_mib + DRAIN_SLACK_MIB
                && now - at >= CUT_JUDGE_AFTER_S
                && cut_judgement_due(&st, now - at, used_before, used, from - to)
            {
                st.last_cut = None;
                let (before, after, what) = cut_measure(&st, used_before, used);
                st.cut_tex_before = None;
                info!("vram: texture pool cut {from:.0} → {to:.0} MiB gave back {:.0} MiB {what} ({before:.0} → {after:.0}); allocator {used_before:.0} → {used:.0}", before - after);
                if cut_effective(before, after, from - to) {
                    st.pool_cut_stalled = false;
                } else {
                    st.pool_cut_stalled = true;
                    st.cut_hold_until = now + CUT_STALL_HOLD_S;
                    warn!(
                        "vram: texture pool cut {from:.0} → {to:.0} MiB freed only {:.0} MiB {what} ({before:.0} → {after:.0}; allocator {used_before:.0} → {used:.0}; driver {}): pool held for {CUT_STALL_HOLD_S:.0} s (cutting on would churn textures without freeing their blocks; the hardware governor takes over)",
                        before - after,
                        driver.map_or("n/a".into(), |(u, b)| format!("{u:.0}/{b:.0}"))
                    );
                }
            }
            let mut want = next_pool(ts.pool_mib, committed, used, budget, own, st.cap);
            // Pool already at HL's floor, the driver near paging, our use over its live budget:
            // give back below the floor (see `paging_floor_mib`).
            if want >= ts.pool_mib - 1.0 && driver.is_some_and(near_paging) && let Some(w) = paging_cut(ts.pool_mib, committed, used, budget, paging_floor_mib()) {
                want = w;
            }
            // An ineffective cut's hold: no cuts (grows still pass).
            if want < ts.pool_mib - 1.0 && now < st.cut_hold_until {
                want = ts.pool_mib;
            }
            // rc176: no new cut while the last one is still giving memory back (see
            // `cut_judgement_due`), unless our own 85 % (real OOM risk) is passed.
            if want < ts.pool_mib - 1.0 && cut_judge_textures() && st.last_cut.is_some() && used <= total * BUDGET_FRACTION {
                want = ts.pool_mib;
            }
            // RC26 §10b: the texture pool is the last lever: no cut while far meshes are still
            // evicting (bounded; see `meshevict::pool_cut_deferred`).
            if want < ts.pool_mib - 1.0 && defer_cut {
                mesh_evict.note_deferred();
                want = ts.pool_mib;
            }
            // Never grow back into the paging zone (render-47: 1500 → 2268 regrowth right after a
            // near-paging cut); a grow then a re-cut is a cut/grow cycle.
            if want > ts.pool_mib && driver.is_some_and(|d| !may_grow(d)) {
                want = ts.pool_mib;
            }
            // RC28b: growth ceilings (see `lever_ceiling`, `texture_total_ceiling`): the far tiers
            // and far meshes come back before the pool regrows, and the pool plus the textures
            // outside it stay within the card-sized cap (UE: the pool budgets all textures).
            if want > ts.pool_mib {
                let evicted = super::meshevict::EVICTED_BYTES.load(Ordering::Relaxed) as f32 / MIB as f32;
                let lever = lever_ceiling(ts.pool_mib, st.far_shed, super::meshevict::pressure(), used, evicted, budget);
                let textures = texture_total_ceiling(ts.pool_mib, committed, gpu_tex_mib, st.cap);
                let ceiling = lever.min(textures);
                if want > ceiling + 1.0 {
                    if now - st.last_ceiling_log >= 60.0 {
                        st.last_ceiling_log = now;
                        info!(
                            "vram: texture pool {:.0} MiB stays (wanted {want:.0}): {}",
                            ts.pool_mib,
                            if lever <= textures {
                                if st.far_shed { "the far-tier shed is on; far tiers return before the pool regrows above HL's floor".to_string() } else { format!("far meshes are evicted ({evicted:.0} MiB); they return before the pool regrows") }
                            } else {
                                format!("textures outside the pool ({:.0} MiB) plus the pool reach the {:.0} MiB cap (OPENHL_POOL_COUNTS_ALL_TEXTURES=0 = off)", (gpu_tex_mib - committed).max(0.0), st.cap)
                            }
                        );
                    }
                    want = ceiling.max(ts.pool_mib);
                }
            }
            if pool_ramp() {
                want = ramp_gate(want, ts.pool_mib, now - st.calm_since, now - st.last_grow);
            }
            if want > ts.pool_mib + 1.0 {
                st.last_grow = now;
            } else if want < ts.pool_mib - 1.0 {
                st.calm_since = now;
            }
            if (want - ts.pool_mib).abs() >= 1.0 {
                warn!("vram: {used:.0} of {total:.0} MiB in use (allocated {}, budget {budget:.0}, driver {}; mesh slabs {:.0} MiB in {}): texture pool {:.0} → {want:.0} MiB", st.allocated_mib.map_or("?".into(), |a| format!("{a:.0}")), driver.map_or("n/a".into(), |(u, b)| format!("{u:.0}/{b:.0}")), slabs.0, slabs.1, ts.pool_mib);
                if want < ts.pool_mib {
                    st.last_cut = Some((now, used, ts.pool_mib, want));
                    st.cut_tex_before = st.split.as_ref().map(texture_reserved_mib);
                }
                st.split_burst_until = now + 30.0;
                ts.pool_mib = want;
                st.last_log = now;
            }
        }
        if now - st.last_log >= 10.0 {
            st.last_log = now;
            info!(
                "vram: {} of {total:.0} MiB in use ({}; allocated {}) (budget {budget:.0}, driver {}); mesh slabs {:.0} MiB in {}; texture pool {:.0} MiB{}{} | assets: {}",
                st.used_mib.map_or("?".into(), |u| format!("{u:.0}")),
                if measure_reserved() { "reserved" } else { "allocated" },
                st.allocated_mib.map_or("?".into(), |a| format!("{a:.0}")),
                driver.map_or("n/a".into(), |(u, b)| format!("{u:.0}/{b:.0}")),
                slabs.0,
                slabs.1,
                ts.pool_mib,
                st.outside_pool_mib.map_or(String::new(), |o| format!(" (+{o:.0} MiB of textures outside it)")),
                if st.far_shed { "; far-tier shed ON" } else { "" },
                assets.describe()
            );
        }
    }
}


/// render-102 (hall slow state = 60-70 ms `surface acquire`): the window's state, logged on every
/// focus / occlusion change and every 10 s. DWM throttles the presents of covered / background
/// windows; this lines the stalls up with it. Present mode, frame latency, size, position and the
/// monitors (refresh rate, whether the window spans more than one).
fn window_state_log(
    time: Res<Time<Real>>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    monitors: Query<&bevy::window::Monitor>,
    mut focused: MessageReader<bevy::window::WindowFocused>,
    mut occluded: MessageReader<bevy::window::WindowOccluded>,
    mut st: Local<(f32, Option<bool>)>,
) {
    let mut changed = false;
    for e in focused.read() {
        info!("window: focus {}", if e.focused { "gained" } else { "LOST" });
        changed = true;
    }
    for e in occluded.read() {
        st.1 = Some(e.occluded);
        info!("window: {}", if e.occluded { "OCCLUDED (fully covered / minimized)" } else { "visible again" });
        changed = true;
    }
    let now = time.elapsed_secs();
    if !changed && now - st.0 < 10.0 {
        return;
    }
    st.0 = now;
    let Ok(w) = windows.single() else { return };
    let pos = match w.position {
        bevy::window::WindowPosition::At(p) => Some(p),
        _ => None,
    };
    let (ww, wh) = (w.resolution.physical_width() as i32, w.resolution.physical_height() as i32);
    let mons: Vec<String> = monitors
        .iter()
        .map(|m| {
            let (mx, my, mw, mh) = (m.physical_position.x, m.physical_position.y, m.physical_width as i32, m.physical_height as i32);
            let overlap = pos.is_some_and(|p| p.x < mx + mw && p.x + ww > mx && p.y < my + mh && p.y + wh > my);
            format!("{}x{}@{:.0}Hz at ({mx},{my}){}", mw, mh, m.refresh_rate_millihertz.unwrap_or(0) as f32 / 1000.0, if overlap { " [window]" } else { "" })
        })
        .collect();
    let spans = monitors.iter().filter(|m| {
        let (mx, my, mw, mh) = (m.physical_position.x, m.physical_position.y, m.physical_width as i32, m.physical_height as i32);
        pos.is_some_and(|p| p.x < mx + mw && p.x + ww > mx && p.y < my + mh && p.y + wh > my)
    });
    info!(
        "window: focused {} occluded {} mode {:?} present {:?} max frame latency {:?} | {}x{} at {:?} | monitors {} (window on {}): {}",
        w.focused,
        st.1.map_or("?".into(), |o| o.to_string()),
        w.mode,
        w.present_mode,
        w.desired_maximum_frame_latency,
        ww,
        wh,
        pos,
        monitors.iter().count(),
        spans.count(),
        mons.join("; ")
    );
}

/// Bytes of one image as the GPU holds it (all mips and layers).
fn image_bytes(img: &Image) -> u64 {
    let d = &img.texture_descriptor;
    descriptor_bytes(&d.size, d.mip_level_count, d.format, d.dimension)
}

fn descriptor_bytes(
    size: &bevy::render::render_resource::Extent3d,
    mips: u32,
    format: bevy::render::render_resource::TextureFormat,
    dimension: bevy::render::render_resource::TextureDimension,
) -> u64 {
    let (bw, bh) = format.block_dimensions();
    let bs = format.block_copy_size(None).unwrap_or(4) as u64;
    let layers = size.depth_or_array_layers.max(1) as u64;
    let mut total = 0u64;
    for m in 0..mips.max(1) {
        let w = (size.width >> m).max(1).div_ceil(bw) as u64;
        let h = (size.height >> m).max(1).div_ceil(bh) as u64;
        let z = if dimension == bevy::render::render_resource::TextureDimension::D3 { (layers >> m).max(1) } else { layers };
        total += w * h * z * bs;
    }
    total
}

/// Every 30 s (`OPENHL_VRAM_BREAKDOWN=0` off): the GPU allocator's allocations grouped by resource
/// label (digits stripped), and the main world's images by kind, so a VRAM budget problem names
/// its owner (render-1 soak: 7.1 GB with only 1.25 GB in streamed textures and 1.7 GB in mesh slabs).
/// rc93 perf: the four parts (allocator report, images, meshes, tier meshes) run on consecutive
/// frames instead of one (a 28 ms main-thread frame every 30 s in flight);
/// `OPENHL_VRAM_BREAKDOWN_SLICED=0`: all in one frame (rc92).
pub fn breakdown_sliced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::rc93_switch("OPENHL_VRAM_BREAKDOWN_SLICED", true))
}

/// rc93: the parts [`breakdown`] runs this frame: (allocator, images, meshes, tiers), and the next step.
fn breakdown_step(step: u8, sliced: bool) -> ([bool; 4], u8) {
    if !sliced {
        return ([step == 1; 4], 0);
    }
    let mut on = [false; 4];
    if (1..=4).contains(&step) {
        on[step as usize - 1] = true;
    }
    (on, if (1..4).contains(&step) { step + 1 } else { 0 })
}

fn breakdown(
    time: Res<Time<Real>>,
    device: Option<Res<RenderDevice>>,
    images: Res<Assets<Image>>,
    meshes: Res<Assets<Mesh>>,
    stream: Option<Res<crate::texstream::TexStream>>,
    server: Res<AssetServer>,
    gpu_images: Option<Res<GpuImageStats>>,
    audit: Option<Res<LeakAudit>>,
    tiers: Option<Res<crate::world::tier::Tiers>>,
    parts: TierParts,
    cams: Query<&GlobalTransform, With<Camera3d>>,
    mesh_mem: Option<Res<crate::meshmem::MeshMem>>,
    mut last: Local<f32>,
    mut step: Local<u8>,
) {
    let now = time.elapsed_secs();
    if *step == 0 {
        if now - *last < 30.0 || std::env::var("OPENHL_VRAM_BREAKDOWN").is_ok_and(|v| v == "0") {
            return;
        }
        *last = now;
        *step = 1;
    }
    let (on, next) = breakdown_step(*step, breakdown_sliced());
    *step = next;
    let t0 = std::time::Instant::now();
    if on[0]
        && let Some(r) = device.as_ref().and_then(|d| d.wgpu_device().generate_allocator_report()) {
        let mut by: std::collections::HashMap<String, (u64, u32)> = std::collections::HashMap::new();
        for a in &r.allocations {
            let k: String = a.name.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).take(60).collect();
            let e = by.entry(k).or_default();
            e.0 += a.size;
            e.1 += 1;
        }
        let mut v: Vec<_> = by.into_iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.0));
        let top: Vec<String> = v.iter().take(14).map(|(k, (b, n))| format!("{k} ×{n}: {:.0}", mib(*b))).collect();
        info!("vram breakdown: allocated {:.0} MiB in {} allocations, reserved {:.0} MiB | {}", mib(r.total_allocated_bytes), r.allocations.len(), mib(r.total_reserved_bytes), top.join(" | "));
        info!("vram blocks: {}", block_slack(&r));
        let unlabeled = by_count(r.allocations.iter().map(|a| (a.name.as_str(), a.size)), "Unlabeled texture");
        if let Some(g) = &gpu_images {
            info!(
                "vram breakdown: render world GpuImages ×{}: {:.0} MiB (allocator unlabeled textures ×{}: {:.0} MiB; the excess is textures kept alive outside the render assets) | material slabs {} with {} materials holding {} texture views ({} stale: no GpuImage, max refs {}); non-bindless material groups {}",
                g.0[0].load(Ordering::Relaxed),
                mib(g.0[1].load(Ordering::Relaxed)),
                unlabeled.0,
                mib(unlabeled.1),
                g.0[2].load(Ordering::Relaxed),
                g.0[3].load(Ordering::Relaxed),
                g.0[4].load(Ordering::Relaxed),
                g.0[6].load(Ordering::Relaxed),
                g.0[7].load(Ordering::Relaxed),
                g.0[5].load(Ordering::Relaxed)
            );
        }
    }
    if on[0]
        && let Some(line) = audit.and_then(|a| a.0.lock().ok().map(|s| s.clone())).filter(|s| !s.is_empty())
    {
        info!("vram leak audit: {line}");
    }
    if on[1] {
        breakdown_images(&images, stream.as_deref(), &server);
    }
    if on[2] {
        breakdown_meshes(&meshes, mesh_mem.as_deref());
    }
    if on[3] {
        breakdown_tiers(&meshes, mesh_mem.as_deref(), tiers.as_deref(), &parts, &cams);
    }
    // rc93 perf (diagnostic, `OPENHL_PERF_HITCH`): what each part costs the main thread.
    if crate::perf::hitch_threshold().is_some() {
        info!("perf vram breakdown parts {on:?}: {:.1} ms", t0.elapsed().as_secs_f32() * 1000.0);
    }
}

fn breakdown_images(images: &Assets<Image>, stream: Option<&crate::texstream::TexStream>, server: &AssetServer) {
    // Main-world images by kind (data may be gone for render-only images; descriptors stay).
    let mut kinds: std::collections::BTreeMap<&'static str, (u64, u32)> = std::collections::BTreeMap::new();
    let mut big: Vec<(u64, String)> = vec![];
    // Outside the texture streamer's pool: total, and the biggest by source.
    let (mut outside, mut outside_n) = (0u64, 0u32);
    let mut out_big: Vec<(u64, String)> = vec![];
    for (id, img) in images.iter() {
        let d = &img.texture_descriptor;
        let b = image_bytes(img);
        let kind = match (d.dimension, img.texture_view_descriptor.as_ref().and_then(|v| v.dimension)) {
            (bevy::render::render_resource::TextureDimension::D3, _) => "3d",
            (_, Some(bevy::render::render_resource::TextureViewDimension::Cube)) => "cube",
            (_, _) if d.size.depth_or_array_layers > 1 => "array",
            _ if d.format.is_compressed() => "2d compressed",
            _ => "2d uncompressed",
        };
        let e = kinds.entry(kind).or_default();
        e.0 += b;
        e.1 += 1;
        if !stream.is_some_and(|s| s.owns(id)) {
            outside += b;
            outside_n += 1;
            if b >= 4 * MIB {
                let src = server.get_path(id).map_or_else(|| "(generated)".to_string(), |p| p.to_string());
                out_big.push((b, format!("{} {}x{}x{} {:?} {:.0} MiB", src, d.size.width, d.size.height, d.size.depth_or_array_layers, d.format, mib(b))));
            }
        }
        if b > 16 * MIB {
            big.push((b, format!("{}x{}x{} {:?} {:.0} MiB", d.size.width, d.size.height, d.size.depth_or_array_layers, d.format, mib(b))));
        }
    }
    big.sort_by_key(|e| std::cmp::Reverse(e.0));
    let k: Vec<String> = kinds.iter().map(|(k, (b, n))| format!("{k} ×{n}: {:.0}", mib(*b))).collect();
    let bg: Vec<&str> = big.iter().take(8).map(|(_, s)| s.as_str()).collect();
    info!("vram breakdown: images {} | biggest: {}", k.join(" | "), bg.join("; "));
    out_big.sort_by_key(|e| std::cmp::Reverse(e.0));
    let ob: Vec<&str> = out_big.iter().take(12).map(|(_, s)| s.as_str()).collect();
    info!(
        "vram breakdown: images outside the texture pool ×{outside_n}: {:.0} MiB ({} of them ≥ 4 MiB) | biggest: {}",
        mib(outside),
        out_big.len(),
        ob.join("; ")
    );
}

fn breakdown_meshes(meshes: &Assets<Mesh>, mem: Option<&crate::meshmem::MeshMem>) {
    // Meshes still holding CPU data (main+render usage): vertex bytes by kind. Render-only meshes
    // have dropped their data and only count, except world meshes released after their upload
    // (`meshmem`), whose sizes were kept: they count as static.
    let (mut skinned, mut morph, mut statics, mut gone) = ((0u64, 0u32), (0u64, 0u32), (0u64, 0u32), 0u32);
    let mut stride: std::collections::BTreeMap<u64, u32> = std::collections::BTreeMap::new();
    for (id, m) in meshes.iter() {
        // Render-only meshes have handed their data to the render world: every plain accessor
        // panics on them (the `npc_cost_log` crash in render-3), so test with a `try_` one first.
        if m.try_contains_attribute(Mesh::ATTRIBUTE_POSITION).is_err() {
            match mem.and_then(|x| x.facts(id)) {
                Some(f) => {
                    statics.0 += f.gpu_bytes();
                    statics.1 += 1;
                    *stride.entry(f.vertex_size as u64).or_default() += 1;
                }
                None => gone += 1,
            }
            continue;
        }
        let n = m.count_vertices() as u64;
        if n == 0 {
            gone += 1;
            continue;
        }
        let vs = m.get_vertex_size();
        let b = n * vs + m.indices().map_or(0, |i| i.len() as u64 * 4);
        *stride.entry(vs).or_default() += 1;
        let slot = if m.contains_attribute(Mesh::ATTRIBUTE_JOINT_INDEX) {
            &mut skinned
        } else if m.try_has_morph_targets().unwrap_or(false) {
            &mut morph
        } else {
            &mut statics
        };
        slot.0 += b;
        slot.1 += 1;
    }
    let st: Vec<String> = stride.iter().rev().take(6).map(|(s, n)| format!("{s} B ×{n}")).collect();
    info!(
        "vram breakdown: meshes static ×{}: {:.0} MiB, skinned ×{}: {:.0} MiB, morph ×{}: {:.0} MiB, render-only ×{gone} | vertex strides {}",
        statics.1,
        mib(statics.0),
        skinned.1,
        mib(skinned.0),
        morph.1,
        mib(morph.0),
        st.join(", ")
    );
}

type TierParts<'w, 's> = Query<'w, 's, (&'static crate::world::tier::TierMember, &'static Mesh3d), bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>>;

fn breakdown_tiers(meshes: &Assets<Mesh>, mem: Option<&crate::meshmem::MeshMem>, tiers: Option<&crate::world::tier::Tiers>, parts: &TierParts, cams: &Query<&GlobalTransform, With<Camera3d>>) {
    // RC5 hall census: which tiers hold the mesh memory (unique meshes, CPU-side bytes; render-only
    // meshes count as 0). Detail/proxy tiers far from the camera are what an interior could drop.
    if let Some(tiers) = tiers {
        let cam = cams.iter().next().map(GlobalTransform::translation);
        let info: std::collections::HashMap<crate::world::tier::TierId, (String, Option<f32>)> = tiers
            .iter()
            .map(|t| (t.id, (t.key.to_string(), t.bounds.zip(cam).map(|((lo, hi), c)| (c - c.clamp(lo, hi)).length()))))
            .collect();
        let mut per: std::collections::HashMap<crate::world::tier::TierId, (std::collections::HashSet<AssetId<Mesh>>, u32)> = std::collections::HashMap::new();
        for (m, mesh) in parts {
            let e = per.entry(m.0).or_default();
            e.0.insert(mesh.0.id());
            e.1 += 1;
        }
        let mut rows: Vec<(u64, String)> = vec![];
        let (mut total, mut far) = (0u64, 0u64);
        for (id, (set, n)) in &per {
            let bytes: u64 = set.iter().map(|i| crate::meshmem::gpu_bytes(meshes, mem, *i)).sum();
            let (name, dist) = info.get(id).cloned().unwrap_or(("(unloading)".into(), None));
            total += bytes;
            if dist.is_some_and(|d| d > 150.0) {
                far += bytes;
            }
            rows.push((bytes, format!("{name} {:.0} MiB ({} meshes, {n} parts, {})", mib(bytes), set.len(), dist.map_or("? m".to_string(), |d| format!("{d:.0} m")))));
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        info!(
            "vram breakdown: tier meshes {:.0} MiB in {} tiers ({:.0} MiB in tiers over 150 m from the camera) | top: {}",
            mib(total),
            per.len(),
            mib(far),
            rows.iter().take(14).map(|r| r.1.as_str()).collect::<Vec<_>>().join("; ")
        );
    }
}

/// (count, bytes) of the allocator's allocations with this exact name.
/// Allocator blocks by occupancy (the ~2 GB reserved-over-allocated slack, session 5): how many
/// blocks are empty / under a quarter used, what they reserve, and the block-size histogram.
fn block_slack(r: &wgpu::AllocatorReport) -> String {
    let (mut empty, mut empty_b, mut low, mut low_b, mut low_used) = (0usize, 0u64, 0usize, 0u64, 0u64);
    let mut sizes: std::collections::BTreeMap<u64, (usize, u64)> = std::collections::BTreeMap::new();
    for b in &r.blocks {
        let used: u64 = r.allocations.get(b.allocations.clone()).map_or(0, |a| a.iter().map(|x| x.size).sum());
        let e = sizes.entry(b.size / MIB).or_default();
        e.0 += 1;
        e.1 += b.size - used.min(b.size);
        if used == 0 {
            empty += 1;
            empty_b += b.size;
        } else if used * 4 < b.size {
            low += 1;
            low_b += b.size;
            low_used += used;
        }
    }
    let hist: Vec<String> = sizes.iter().map(|(s, (n, free))| format!("{s} MiB x{n} ({:.0} free)", mib(*free))).collect();
    format!(
        "{} blocks; empty {empty} ({:.0} MiB); under 25 % used {low} ({:.0} MiB reserved, {:.0} used) | {}",
        r.blocks.len(),
        mib(empty_b),
        mib(low_b),
        mib(low_used),
        hist.join(", ")
    )
}

fn by_count<'a>(allocations: impl Iterator<Item = (&'a str, u64)>, name: &str) -> (u64, u64) {
    allocations.filter(|(n, _)| *n == name).fold((0, 0), |(n, b), (_, size)| (n + 1, b + size))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// render-43 B1 crash (wgpu validation: a main-pass multidraw kept a pipeline specialized for
    /// the view's old IRRADIANCE_VOLUME key). Headless reproduction of the two ways a binned entry
    /// outlived its pipeline, on the vendored bevy_render phase.
    mod stale_phase_entries {
        use bevy::{
            asset::{AssetId, UntypedAssetId},
            core_pipeline::core_3d::{Opaque3d, Opaque3dBatchSetKey, Opaque3dBinKey},
            ecs::entity::Entity,
            material::labels::DrawFunctionId,
            render::{
                mesh::allocator::MeshSlabs,
                render_phase::{BinnedRenderPhaseType, InputUniformIndex, ViewBinnedRenderPhases},
                render_resource::CachedRenderPipelineId,
                sync_world::MainEntity,
                batching::gpu_preprocessing::GpuPreprocessingMode,
                view::RetainedViewEntity,
            },
        };

        fn key(pipeline: usize) -> Opaque3dBatchSetKey {
            Opaque3dBatchSetKey {
                pipeline: CachedRenderPipelineId::new(pipeline),
                draw_function: DrawFunctionId(0),
                material_bind_group_index: Some(0),
                slabs: MeshSlabs::default(),
                lightmap_slab: None,
            }
        }

        fn bin() -> Opaque3dBinKey {
            Opaque3dBinKey { asset_id: UntypedAssetId::from(AssetId::<bevy::mesh::Mesh>::default()) }
        }

        fn pipelines(phase: &bevy::render::render_phase::BinnedRenderPhase<Opaque3d>) -> Vec<usize> {
            phase.multidrawable_meshes.keys().map(|k| k.pipeline.id()).collect()
        }

        #[test]
        fn rekeyed_entity_leaves_no_orphan_and_view_wipe_drops_invisible_entries() {
            let view = RetainedViewEntity::new(MainEntity::from(Entity::from_index(bevy::ecs::entity::EntityIndex::from_raw_u32(1).unwrap())), None, 0);
            let mut phases = ViewBinnedRenderPhases::<Opaque3d>::default();
            phases.prepare_for_new_frame(view, GpuPreprocessingMode::Culling);
            let phase = phases.get_mut(&view).unwrap();
            let a = MainEntity::from(Entity::from_index(bevy::ecs::entity::EntityIndex::from_raw_u32(10).unwrap()));
            let b = MainEntity::from(Entity::from_index(bevy::ecs::entity::EntityIndex::from_raw_u32(11).unwrap()));
            let add = |phase: &mut bevy::render::render_phase::BinnedRenderPhase<Opaque3d>, e, p| {
                phase.add(key(p), bin(), (Entity::PLACEHOLDER, e), InputUniformIndex(0), BinnedRenderPhaseType::MultidrawableMesh)
            };
            // Re-added under a new pipeline without a remove: stock Bevy kept the old batch set.
            add(phase, a, 1);
            add(phase, a, 2);
            assert_eq!(pipelines(phase), vec![2], "old-pipeline batch set orphaned");
            phase.remove(a);
            assert!(pipelines(phase).is_empty());
            // A view key change dequeues the visible entities; an entry nobody dequeues (b, whose
            // removal was missed) must not survive with its old-key pipeline.
            add(phase, a, 1);
            add(phase, b, 1);
            phase.remove(a);
            assert_eq!(phase.openhl_remove_all(), 1);
            assert!(pipelines(phase).is_empty());
            // A true orphan: the cache key was overwritten (update_cache) while the bin entry
            // stayed. Only the physical clear on a wipe can reach it (Codex review).
            add(phase, a, 3);
            phase.update_cache(a, None);
            phase.remove(a);
            assert_eq!(pipelines(phase), vec![3], "orphan survives a plain remove");
            assert_eq!(phase.openhl_remove_all(), 1);
            assert!(pipelines(phase).is_empty(), "the wipe clears the physical bins");
        }
    }

    /// rc176: shared vs own blocks, and the texture side a cut is judged by.
    #[test]
    fn alloc_split_separates_shared_and_own_blocks() {
        const M: u64 = 1024 * 1024;
        let allocs = [
            ("Unlabeled texture", M),
            ("Unlabeled buffer", M / 2),
            ("Unlabeled texture", 6 * M),
            ("general mesh slab 3 (vertex buffer)", 128 * M),
            ("(wgpu internal) Staging", M / 4),
        ];
        let blocks = [(4 * M, 0..2), (6 * M, 2..3), (128 * M, 3..4), (4 * M, 4..5)];
        let s = split_blocks(&blocks, &allocs);
        assert_eq!((s.shared_blocks, s.shared_reserved, s.shared_used, s.shared_tex), (2, 8 * M, M + M / 2 + M / 4, M));
        assert_eq!((s.own_blocks, s.own_tex, s.own_slab, s.own_other), (2, 6 * M, 128 * M, 0));
        assert_eq!((s.staging, s.low_blocks, s.low_reserved), (M / 4, 1, 4 * M));
        assert_eq!(texture_reserved_mib(&s), 14.0);
    }

    /// OpenHL patch in vendored bevy_render (cachefix, render-125 COLDB "stretched sheets"): a mesh
    /// modified in place after it was placed (hlmaterial's retangent / vertex-colour drop,
    /// skin_compact) is freed and placed again; when it lands elsewhere, `allocate_and_free_meshes`
    /// reports it in `MeshesRelocated` so bevy_pbr patches its already-prepared instances' offsets.
    /// First placements and same-place re-uploads are not reported. On wgpu's noop backend.
    #[test]
    fn modified_mesh_that_moves_is_relocated() {
        use std::sync::Arc;

        use bevy::{
            asset::{RenderAssetUsages, uuid::Uuid},
            ecs::system::RunSystemOnce,
            mesh::{Indices, MeshVertexBufferLayouts, PrimitiveTopology},
            render::{
                mesh::{
                    RenderMesh,
                    allocator::{MeshAllocator, MeshAllocatorSettings, MeshesRelocated, OPENHL_MESHES_REPLACED, allocate_and_free_meshes},
                },
                render_asset::ExtractedAssets,
                renderer::{RenderAdapter, RenderDevice, RenderQueue, WgpuWrapper},
            },
        };
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions { noop: wgpu::NoopBackendOptions { enable: true }, ..Default::default() },
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = bevy::tasks::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("noop adapter");
        let (device, queue) = bevy::tasks::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })).expect("noop device");
        let mut world = World::new();
        world.insert_resource(RenderAdapter(Arc::new(WgpuWrapper::new(adapter))));
        world.insert_resource(RenderDevice::from(device));
        world.insert_resource(RenderQueue(Arc::new(WgpuWrapper::new(queue))));
        world.insert_resource(MeshAllocatorSettings::default());
        world.insert_resource(MeshVertexBufferLayouts::default());
        world.insert_resource(MeshesRelocated::default());
        world.init_resource::<MeshAllocator>();
        let mesh = |normals: bool| {
            let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32, 0.0, 0.0]; 64]);
            if normals {
                m.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0f32, 0.0, 1.0]; 64]);
            }
            m.insert_indices(Indices::U32((0..64).collect()));
            m
        };
        let id = |n: u128| AssetId::<Mesh>::Uuid { uuid: Uuid::from_u128(n) };
        let mut frame = |w: &mut World, mid: AssetId<Mesh>, m: Mesh, modified: bool| {
            let mut ex = ExtractedAssets::<RenderMesh>::default();
            ex.extracted.push((mid, m));
            ex.added.insert(mid);
            if modified {
                ex.modified.insert(mid);
            }
            w.insert_resource(ex);
            w.run_system_once(allocate_and_free_meshes).unwrap();
            std::mem::take(&mut w.resource_mut::<MeshesRelocated>().0)
        };
        let (a, b) = (id(1), id(2));
        assert!(frame(&mut world, a, mesh(false), false).is_empty(), "first placement");
        assert!(frame(&mut world, b, mesh(false), false).is_empty(), "first placement");
        let start = |w: &World| w.resource::<MeshAllocator>().mesh_vertex_slice(&a).map(|s| (s.buffer.id(), s.range.start));
        let before = start(&world);
        // The retangent / vertex-colour drop shape: another vertex layout, so another slab.
        let moved = frame(&mut world, a, mesh(true), true);
        assert_ne!(start(&world), before, "the modified mesh must have moved");
        assert_eq!(moved, vec![a], "a modified mesh placed elsewhere is relocated");
        assert!(OPENHL_MESHES_REPLACED.load(std::sync::atomic::Ordering::Relaxed) > 0);
        // A mesh removed while an instance may still use it: reported, so that instance draws nothing.
        let mut ex = ExtractedAssets::<RenderMesh>::default();
        ex.removed.insert(b);
        world.insert_resource(ex);
        world.run_system_once(allocate_and_free_meshes).unwrap();
        assert_eq!(std::mem::take(&mut world.resource_mut::<MeshesRelocated>().0), vec![b], "a removed placed mesh is reported");
        assert!(world.resource::<MeshAllocator>().mesh_vertex_slice(&b).is_none());
    }

    /// RC30 shards watch: the vendored allocator / bevy_pbr offset bookkeeping (vendored crates
    /// can't be tested in place). On wgpu's noop backend.
    mod rc30_relocate {
        use std::sync::Arc;

        use bevy::{
            asset::{RenderAssetUsages, uuid::Uuid},
            ecs::system::RunSystemOnce,
            mesh::{Indices, MeshVertexBufferLayouts, PrimitiveTopology},
            pbr::{MeshInputUniform, openhl_relocate_repair, openhl_repaired_input},
            prelude::*,
            render::{
                mesh::{
                    RenderMesh,
                    allocator::{
                        MeshAllocator, MeshAllocatorSettings, MeshesRelocated, OpenhlChurnGate, OpenhlChurnSettings, OpenhlDraw,
                        allocate_and_free_meshes,
                    },
                },
                render_asset::ExtractedAssets,
                renderer::{RenderAdapter, RenderDevice, RenderQueue, WgpuWrapper},
            },
        };

        fn world(compact: bool) -> World {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::NOOP,
                backend_options: wgpu::BackendOptions { noop: wgpu::NoopBackendOptions { enable: true }, ..Default::default() },
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter = bevy::tasks::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("noop adapter");
            let (device, queue) = bevy::tasks::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })).expect("noop device");
            let mut world = World::new();
            world.insert_resource(RenderAdapter(Arc::new(WgpuWrapper::new(adapter))));
            world.insert_resource(RenderDevice::from(device));
            world.insert_resource(RenderQueue(Arc::new(WgpuWrapper::new(queue))));
            let mut settings = MeshAllocatorSettings::default();
            settings.slab_allocator_settings.compaction.enabled = compact;
            settings.slab_allocator_settings.compaction.min_slab_bytes = 0;
            // Small slabs, so the test meshes share a slab that a repack can shrink.
            settings.slab_allocator_settings.min_slab_size = 1024;
            settings.slab_allocator_settings.max_slab_size = 32768;
            settings.slab_allocator_settings.large_threshold = 32768;
            world.insert_resource(settings);
            world.insert_resource(MeshVertexBufferLayouts::default());
            world.insert_resource(MeshesRelocated::default());
            world.init_resource::<MeshAllocator>();
            world
        }

        fn mesh(indexed: bool) -> Mesh {
            let mut m = Mesh::new(PrimitiveTopology::TriangleList, RenderAssetUsages::default());
            m.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0f32, 0.0, 0.0]; 64]);
            if indexed {
                m.insert_indices(Indices::U32((0..64).collect()));
            }
            m
        }

        fn id(n: u128) -> AssetId<Mesh> {
            AssetId::<Mesh>::Uuid { uuid: Uuid::from_u128(n) }
        }

        fn place(w: &mut World, meshes: Vec<(AssetId<Mesh>, Mesh)>, removed: &[AssetId<Mesh>]) {
            let mut ex = ExtractedAssets::<RenderMesh>::default();
            for (i, m) in meshes {
                ex.added.insert(i);
                ex.extracted.push((i, m));
            }
            ex.removed.extend(removed.iter().copied());
            w.insert_resource(ex);
            w.run_system_once(allocate_and_free_meshes).unwrap();
        }

        /// Draw ranges cached before a compaction and refreshed ONLY for the meshes it reports as
        /// moved equal the allocator's truth for every live mesh afterwards: a mesh that moved
        /// without being reported would draw another mesh's data (the shards).
        #[test]
        fn compaction_reports_every_moved_mesh() {
            let mut w = world(true);
            let ids: Vec<_> = (1..=24u128).map(id).collect();
            place(&mut w, ids.iter().map(|i| (*i, mesh(true))).collect(), &[]);
            let alloc = w.resource::<MeshAllocator>();
            let mut by_place: Vec<_> = ids.iter().map(|i| (alloc.openhl_expected_draw(i).expect("placed").first_vertex, *i)).collect();
            by_place.sort();
            // Keep the four highest-placed meshes: they must move down.
            let keep: Vec<_> = by_place.iter().rev().take(4).map(|(_, i)| *i).collect();
            let freed: Vec<_> = ids.iter().copied().filter(|i| !keep.contains(i)).collect();
            place(&mut w, vec![], &freed);
            w.resource_mut::<MeshesRelocated>().0.clear();
            let mut cached: std::collections::HashMap<AssetId<Mesh>, OpenhlDraw> =
                keep.iter().map(|i| (*i, w.resource::<MeshAllocator>().openhl_expected_draw(i).unwrap())).collect();
            let settings = w.remove_resource::<MeshAllocatorSettings>().unwrap();
            let settings = &settings.slab_allocator_settings;
            let (d, q) = (w.resource::<RenderDevice>().clone(), w.resource::<RenderQueue>().clone());
            let (mut compactions, mut moved) = (0, 0);
            loop {
                let mut alloc = w.resource_mut::<MeshAllocator>();
                let Some(r) = alloc.compact_one_slab(&d, &q, settings, |_| true) else { break };
                compactions += 1;
                moved += r.moved.len();
                for key in &r.moved {
                    cached.insert(key.mesh_id, alloc.openhl_expected_draw(&key.mesh_id).unwrap());
                }
                assert!(compactions < 16, "compaction never settles");
            }
            assert!(compactions > 0 && moved > 0, "the layout should force a repack");
            let alloc = w.resource::<MeshAllocator>();
            for i in &keep {
                assert_eq!(cached[i], alloc.openhl_expected_draw(i).unwrap(), "{i:?} moved without being reported");
            }
            assert!(freed.iter().all(|i| alloc.openhl_expected_draw(i).is_none()), "freed meshes draw nothing");
        }

        /// A non-indexed mesh draws its vertex range (first index 0, count = vertices).
        #[test]
        fn expected_draw_non_indexed() {
            let mut w = world(false);
            place(&mut w, vec![(id(1), mesh(false)), (id(2), mesh(true))], &[]);
            let alloc = w.resource::<MeshAllocator>();
            let a = alloc.openhl_expected_draw(&id(1)).unwrap();
            assert_eq!((a.first_index, a.count), (0, 64));
            let b = alloc.openhl_expected_draw(&id(2)).unwrap();
            assert_eq!(b.count, 64);
            assert_eq!(b.first_index, alloc.mesh_index_slice(&id(2)).unwrap().range.start);
            assert!(alloc.openhl_expected_draw(&id(3)).is_none());
        }

        /// The repair rewrites a stale range (all three fields) from the allocator, leaves a
        /// correct one alone, and stops a slice-less mesh drawing.
        #[test]
        fn repaired_input_follows_the_allocator() {
            let input = |fv: u32, fi: u32, n: u32| MeshInputUniform { first_vertex_index: fv, first_index_index: fi, index_count: n, ..Default::default() };
            let d = OpenhlDraw { first_vertex: 100, first_index: 300, count: 36 };
            assert!(openhl_repaired_input(&input(100, 300, 36), Some(d)).is_none());
            let f = openhl_repaired_input(&input(4000, 9000, 36), Some(d)).unwrap();
            assert_eq!((f.first_vertex_index, f.first_index_index, f.index_count), (100, 300, 36));
            assert_eq!(openhl_repaired_input(&input(100, 300, 12), Some(d)).unwrap().index_count, 36);
            assert_eq!(openhl_repaired_input(&input(100, 300, 36), None).unwrap().index_count, 0);
            assert!(openhl_repaired_input(&input(100, 300, 0), None).is_none());
        }

        /// RC31: both RC30 patches are off unless their switch is exactly `1` (the RC30 gate's shard
        /// spot failed with them on); `OPENHL_MESH_COMPACT_CHURN=1` is the RC30 hold (48, 180, 1800),
        /// and an explicit `<meshes>,<quiet>,<max>` still sets its own values.
        #[test]
        fn rc31_defaults_are_off() {
            use bevy::{pbr::openhl_relocate_audit_enabled, render::mesh::allocator::openhl_parse_compact_churn};
            for v in [None, Some(""), Some("0"), Some("off"), Some("true")] {
                assert!(!openhl_relocate_audit_enabled(v), "{v:?}");
                assert_eq!(openhl_parse_compact_churn(v).threshold, 0, "{v:?}");
            }
            assert!(openhl_relocate_audit_enabled(Some("1")));
            let on = openhl_parse_compact_churn(Some("1"));
            assert_eq!((on.threshold, on.quiet, on.max_hold), (48, 180, 1800));
            let custom = openhl_parse_compact_churn(Some("64,90,600"));
            assert_eq!((custom.threshold, custom.quiet, custom.max_hold), (64, 90, 600));
            // Off never holds, whatever the churn.
            assert!(!OpenhlChurnGate::default().held(100_000, 1, openhl_parse_compact_churn(None)));
        }

        /// Churn holds compaction for the quiet period after the last churn frame; a threshold of
        /// 0 never holds; a hold never outlasts `max_hold`; the frame counter may wrap.
        #[test]
        fn churn_gate() {
            let c = OpenhlChurnSettings { threshold: 10, quiet: 5, max_hold: 100 };
            let mut g = OpenhlChurnGate::default();
            assert!(!g.held(3, 1, c));
            assert!(g.held(50, 2, c));
            for f in 3..7 {
                assert!(g.held(0, f, c), "frame {f} is inside the quiet period");
            }
            assert!(!g.held(0, 7, c));
            assert!(!g.held(9, 8, c));
            assert_eq!(g.held_frames, 5);
            assert!(!OpenhlChurnGate::default().held(1000, 1, OpenhlChurnSettings { threshold: 0, ..c }));
            let capped_c = OpenhlChurnSettings { threshold: 10, quiet: 5, max_hold: 3 };
            let mut capped = OpenhlChurnGate::default();
            let held: Vec<bool> = (0..6).map(|f| capped.held(50, f, capped_c)).collect();
            assert_eq!(held, vec![true, true, true, false, false, false]);
            capped.held_frames = 0; // a compaction went through
            assert!(capped.held(50, 6, capped_c));
            let mut w = OpenhlChurnGate::default();
            assert!(w.held(50, u32::MAX - 1, c));
            assert!(w.held(0, 1, c));
            assert!(!w.held(0, 3, c));
        }

        /// The repair system initialises in a World without query conflicts.
        #[test]
        fn repair_system_initialises() {
            let mut world = World::new();
            let mut s = IntoSystem::into_system(openhl_relocate_repair);
            s.initialize(&mut world);
        }
    }

    /// The vendored bevy_render slab compaction (render-fidelity-plan §2.19), exercised on wgpu's
    /// noop backend (vendored crates can't be tested in place: they aren't workspace members).
    mod slab_compaction {
        use std::{borrow::Cow, sync::Arc};

        use bevy::render::{
            render_resource::BufferUsages,
            renderer::{RenderDevice, RenderQueue, WgpuWrapper},
            slab_allocator::{Slab, SlabAllocator, SlabAllocatorSettings, SlabCompactionSettings, SlabItem, SlabItemLayout},
        };

        struct TestItem;
        impl SlabItem for TestItem {
            type Key = u32;
            type Layout = TestLayout;
            fn label() -> Cow<'static, str> {
                "test".into()
            }
        }

        /// Four-byte elements, one per slot.
        #[derive(Clone, PartialEq, Eq, Hash)]
        struct TestLayout;
        impl SlabItemLayout for TestLayout {
            fn size(&self) -> u64 {
                4
            }
            fn elements_per_slot(&self) -> u32 {
                1
            }
            fn buffer_usages(&self) -> BufferUsages {
                BufferUsages::VERTEX
            }
        }

        fn device() -> (RenderDevice, RenderQueue) {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::NOOP,
                backend_options: wgpu::BackendOptions { noop: wgpu::NoopBackendOptions { enable: true }, ..Default::default() },
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter = bevy::tasks::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("noop adapter");
            let (device, queue) = bevy::tasks::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })).expect("noop device");
            (RenderDevice::from(device), RenderQueue(Arc::new(WgpuWrapper::new(queue))))
        }

        /// 256-slot slabs growing to at most 1024.
        fn settings(compact: bool) -> SlabAllocatorSettings {
            SlabAllocatorSettings {
                min_slab_size: 1024,
                max_slab_size: 4096,
                large_threshold: 4096,
                growth_factor: 1.5,
                compaction: SlabCompactionSettings { enabled: compact, min_slab_bytes: 0, ..SlabCompactionSettings::default() },
            }
        }

        fn allocate(a: &mut SlabAllocator<TestItem>, keys: impl Iterator<Item = u32> + Clone, bytes: u64, d: &RenderDevice, q: &RenderQueue) {
            let mut stage = a.stage_allocation();
            for k in keys.clone() {
                stage.allocate(&k, bytes, TestLayout, &settings(false));
            }
            stage.commit(d, q);
            for k in keys {
                a.copy_element_data(&k, bytes as usize, |_| {}, d, q);
            }
        }

        fn free(a: &mut SlabAllocator<TestItem>, keys: impl Iterator<Item = u32>) {
            let mut stage = a.stage_deallocation();
            for k in keys {
                stage.free(&k);
            }
            stage.commit();
        }

        fn range(a: &SlabAllocator<TestItem>, k: u32) -> std::ops::Range<u32> {
            a.slab_allocation_slice(&k, a.key_to_slab[&k]).expect("resident").range
        }

        #[test]
        fn off_unless_enabled() {
            let (d, q) = device();
            let mut a = SlabAllocator::<TestItem>::new();
            allocate(&mut a, 0..12, 256, &d, &q);
            free(&mut a, 1..12);
            assert!(a.compact_one_slab(&d, &q, &settings(false), |_| true).is_none());
            assert!(a.compact_one_slab(&d, &q, &settings(true), |_| false).is_none(), "eligibility ignored");
        }

        #[test]
        fn tail_shrink_moves_nothing() {
            let (d, q) = device();
            let mut a = SlabAllocator::<TestItem>::new();
            allocate(&mut a, 0..12, 256, &d, &q);
            let before = a.slabs_size();
            let kept = range(&a, 0);
            assert_eq!(kept.start, 0);
            free(&mut a, 1..12);
            let r = a.compact_one_slab(&d, &q, &settings(true), |_| true).expect("a mostly empty slab shrinks");
            assert!(r.moved.is_empty(), "a tail shrink moved data");
            assert!(a.slabs_size() < before);
            assert_eq!(r.new_bytes, a.slabs_size());
            assert_eq!(range(&a, 0), kept);
            // Nothing left to gain: a second call does nothing.
            assert!(a.compact_one_slab(&d, &q, &settings(true), |_| true).is_none());
        }

        #[test]
        fn repack_moves_high_survivors_and_keeps_working() {
            let (d, q) = device();
            let mut a = SlabAllocator::<TestItem>::new();
            allocate(&mut a, 0..12, 256, &d, &q);
            let before = a.slabs_size();
            let top = (0..12u32).max_by_key(|&k| range(&a, k).start).unwrap();
            free(&mut a, (0..12).filter(|&k| k != top));
            let r = a.compact_one_slab(&d, &q, &settings(true), |_| true).expect("one high survivor repacks");
            assert_eq!(r.moved, vec![top]);
            assert!(a.slabs_size() < before);
            assert_eq!(range(&a, top), 0..64);

            // The repacked slab allocates, grows and frees normally afterwards, without overlaps.
            allocate(&mut a, 100..110, 256, &d, &q);
            let live: Vec<u32> = (100..110).chain([top]).collect();
            let mut rs: Vec<_> = live
                .iter()
                .filter(|&&k| matches!(a.slabs.get(&a.key_to_slab[&k]), Some(Slab::General(_))))
                .map(|&k| (a.key_to_slab[&k], range(&a, k)))
                .collect();
            rs.sort_by_key(|(id, r)| (*id, r.start));
            for w in rs.windows(2) {
                assert!(w[0].0 != w[1].0 || w[0].1.end <= w[1].1.start, "overlapping allocations");
            }
            free(&mut a, live.into_iter());
            assert_eq!(a.slab_count(), 0, "emptied slabs were not reclaimed");
        }

        /// A slab with allocations still waiting for upload is never compacted.
        #[test]
        fn pending_slabs_are_skipped() {
            let (d, q) = device();
            let mut a = SlabAllocator::<TestItem>::new();
            allocate(&mut a, 0..12, 256, &d, &q);
            free(&mut a, 1..12);
            let mut stage = a.stage_allocation();
            stage.allocate(&50, 256, TestLayout, &settings(false));
            stage.commit(&d, &q);
            assert!(a.compact_one_slab(&d, &q, &settings(true), |_| true).is_none());
        }
    }

    /// The vendored wgpu-core's settled bind-group skip (a settled group's stable textures are
    /// not merged per pass; **off by default**, see `openhl_settled_skip` there: two Codex reviews
    /// found it unsound, and these noop-backend tests only check its bookkeeping, not real
    /// barriers), against the first review's hazards:
    /// 1. a skipped read encoded, then a queue write to one of its textures, then the submit: the
    ///    submit must re-track the group's textures in their sampled state (so the device-tracker
    ///    barriers bring them back from COPY_DST before the buffer runs);
    /// 2. a group over uninitialized textures never settles;
    /// plus an encoder write after a skipped read in the same buffer (tracked as sampled first).
    mod settled_skip {
        use std::num::NonZeroU32;

        const N: usize = 64;
        const SIZE: wgpu::Extent3d = wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };

        struct Fix {
            device: wgpu::Device,
            queue: wgpu::Queue,
            textures: Vec<wgpu::Texture>,
            bg: wgpu::BindGroup,
            target: wgpu::TextureView,
        }

        fn write(queue: &wgpu::Queue, t: &wgpu::Texture) {
            queue.write_texture(t.as_image_copy(), &[0u8; 64], wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) }, SIZE);
        }

        fn fixture(initialized: bool) -> Fix {
            // Opt in for this process (the skip is off by default).
            wgpu_core::openhl_set_settle_skip(true);
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::NOOP,
                backend_options: wgpu::BackendOptions { noop: wgpu::NoopBackendOptions { enable: true }, ..Default::default() },
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter = bevy::tasks::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).expect("noop adapter");
            let (device, queue) = bevy::tasks::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_features: wgpu::Features::TEXTURE_BINDING_ARRAY,
                required_limits: adapter.limits(),
                ..Default::default()
            }))
            .expect("noop device");
            let desc = |usage| wgpu::TextureDescriptor {
                label: None,
                size: SIZE,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            };
            // Stable textures, with Bevy's image usages (sampled + copy destination + copy source).
            let textures: Vec<_> = (0..N)
                .map(|_| device.create_texture(&desc(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC)))
                .collect();
            if initialized {
                for t in &textures {
                    write(&queue, t);
                }
            }
            let views: Vec<_> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
            let refs: Vec<&wgpu::TextureView> = views.iter().collect();
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: NonZeroU32::new(N as u32),
                }],
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &layout, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureViewArray(&refs) }] });
            let target = device.create_texture(&desc(wgpu::TextureUsages::RENDER_ATTACHMENT)).create_view(&Default::default());
            Fix { device, queue, textures, bg, target }
        }

        /// An encoder with one render pass that binds the group.
        fn pass(f: &Fix) -> wgpu::CommandEncoder {
            let mut e = f.device.create_command_encoder(&Default::default());
            {
                let mut rp = e.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &f.target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                });
                rp.set_bind_group(0, &f.bg, &[]);
            }
            e
        }

        /// This thread's (settled, refused uninit, pre-write tracks, rebuilt) since `base`.
        fn since(base: [u64; 4]) -> [u64; 4] {
            let c = wgpu_core::openhl_test_counters();
            [c[0] - base[0], c[1] - base[1], c[2] - base[2], c[3] - base[3]]
        }

        #[test]
        fn skipped_reads_survive_writes_before_submit() {
            let f = fixture(true);
            let base = wgpu_core::openhl_test_counters();
            // Full merge + submit: the group settles.
            f.queue.submit([pass(&f).finish()]);
            assert_eq!(since(base)[0], 1, "the group settles");

            // Codex item 1: a skipped read is encoded, a queue write lands, then the submit.
            let base = wgpu_core::openhl_test_counters();
            let a = pass(&f).finish();
            write(&f.queue, &f.textures[0]);
            f.queue.submit([a]);
            assert_eq!(since(base)[3], N as u64, "every stable texture of the written group is re-tracked as sampled at submit");

            // The write unsettled the group: the next buffer merges in full and it settles again;
            // a skipped read with no write since needs nothing at submit.
            let base = wgpu_core::openhl_test_counters();
            f.queue.submit([pass(&f).finish()]);
            assert_eq!(since(base)[0], 1, "the group settles again");
            let base = wgpu_core::openhl_test_counters();
            f.queue.submit([pass(&f).finish()]);
            assert_eq!(since(base)[3], 0, "an unwritten settled group needs no re-tracking");

            // An encoder write after a skipped read in the same buffer: tracked as sampled first,
            // and the rest of the (now written) group is re-tracked at submit.
            let base = wgpu_core::openhl_test_counters();
            let buf = f.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 1024, usage: wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false });
            let mut e = pass(&f);
            e.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) } },
                f.textures[2].as_image_copy(),
                SIZE,
            );
            f.queue.submit([e.finish()]);
            let d = since(base);
            assert_eq!(d[2], 1, "the copy's texture is tracked as sampled before the write");
            assert_eq!(d[3], N as u64 - 1, "the other textures are re-tracked at submit");
        }

        #[test]
        fn copies_out_of_a_settled_texture_retrack_skipped_reads() {
            let f = fixture(true);
            let base = wgpu_core::openhl_test_counters();
            f.queue.submit([pass(&f).finish()]);
            assert_eq!(since(base)[0], 1, "the group settles");
            // A skipped read is encoded; another buffer copies out of one of its textures (its
            // state becomes COPY_SRC) and is submitted first.
            let base = wgpu_core::openhl_test_counters();
            let a = pass(&f).finish();
            let buf = f.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 1024, usage: wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut b = f.device.create_command_encoder(&Default::default());
            b.copy_texture_to_buffer(
                f.textures[3].as_image_copy(),
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) } },
                SIZE,
            );
            f.queue.submit([b.finish()]);
            f.queue.submit([a]);
            assert_eq!(since(base)[3], N as u64, "the skipped read's textures are re-tracked as sampled");
        }

        #[test]
        fn uninitialized_groups_never_settle() {
            let f = fixture(false);
            let base = wgpu_core::openhl_test_counters();
            f.queue.submit([pass(&f).finish()]);
            let d = since(base);
            assert_eq!((d[0], d[1]), (0, 1), "the settle is refused over uninitialized textures");
        }
    }

    #[test]
    fn warm_tiers_go_first_under_pressure() {
        // Over the live budget with warm tiers: drop them (the cooldown has passed).
        assert!(warm_drop_due(5300.0, 5042.0, Some((6000.0, 6925.0)), 3, 60.0));
        // Near paging by the driver's count alone.
        assert!(warm_drop_due(4000.0, 5042.0, Some((6500.0, 6925.0)), 1, 60.0));
        // Nothing warm, inside the cooldown, or no pressure: nothing to do.
        assert!(!warm_drop_due(5300.0, 5042.0, None, 0, 60.0));
        assert!(!warm_drop_due(5300.0, 5042.0, None, 3, 1.0));
        assert!(!warm_drop_due(4000.0, 5042.0, Some((5000.0, 6925.0)), 3, 60.0));
        // Render lead v22: the biggest one, only when they hold >= 100 MiB together.
        let m = MIB as u64;
        assert_eq!(pick_warm_drop(&[10 * m, 90 * m, 30 * m], 100.0), Some(1));
        assert_eq!(pick_warm_drop(&[10 * m, 20 * m, 30 * m], 100.0), None);
        assert_eq!(pick_warm_drop(&[], 100.0), None);
    }

    /// The guard initialises in a World without a Tiers resource (headless / viewer builds).
    #[test]
    fn guard_initialises_in_world() {
        let mut app = App::new();
        app.insert_resource(MeshSlabStats::default()).init_resource::<VramState>().init_resource::<Time<Real>>().init_resource::<Assets<Image>>().init_resource::<Assets<Mesh>>().init_resource::<Assets<StandardMaterial>>().add_systems(Update, guard);
        app.update();
    }

    /// rc93 perf: the breakdown runs its four parts on four consecutive frames (one frame unsliced),
    /// and the system initialises in a World and runs through them (needs an AssetServer).
    #[test]
    fn breakdown_parts_run_on_consecutive_frames() {
        assert_eq!(breakdown_step(1, false), ([true; 4], 0));
        assert_eq!(breakdown_step(1, true), ([true, false, false, false], 2));
        assert_eq!(breakdown_step(2, true), ([false, true, false, false], 3));
        assert_eq!(breakdown_step(3, true), ([false, false, true, false], 4));
        assert_eq!(breakdown_step(4, true), ([false, false, false, true], 0));
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::asset::AssetPlugin::default())).init_asset::<Image>().init_asset::<Mesh>().add_systems(Update, breakdown);
        for _ in 0..5 {
            app.update();
        }
    }

    /// render-132: the prepare probe initialises without Bevy's batching resources (headless /
    /// no-render worlds) and runs.
    #[test]
    fn prepare_watch_initialises_in_world() {
        let mut app = App::new();
        app.init_resource::<PrepareWatch>().add_systems(Update, (prepare_watch_start, prepare_watch_end).chain());
        app.update();
        assert!(app.world().resource::<PrepareWatch>().t0.is_none(), "the end system closes the bracket");
    }

    /// render-132 TOUR: the far-tier shed enters when the OS has us over its budget (7710/6804 at
    /// 17:02:54, pool held) or near paging with the pool lever spent, holds for its minimum and
    /// until there has been room for a while, and never acts without a driver budget.
    #[test]
    fn far_shed_enters_on_paging_and_leaves_with_room() {
        let off = FAR_SHED_MIN_OFF_S;
        // Over the budget: on, whatever the levers say.
        assert!(far_shed_next(false, Some((7710.0, 6804.0)), false, 0.0, 0.0, 0.0));
        // Near paging (>= 93 %) only with the levers spent.
        assert!(far_shed_next(false, Some((6400.0, 6804.0)), true, 0.0, 0.0, off));
        assert!(!far_shed_next(false, Some((6400.0, 6804.0)), false, 0.0, 0.0, off));
        // Healthy (TOUR2 at the same spot: 5480/6642): off.
        assert!(!far_shed_next(false, Some((5480.0, 6642.0)), true, 0.0, 0.0, off));
        // No driver budget (DX12 / Metal): never on, and an active shed ends.
        assert!(!far_shed_next(false, None, true, 0.0, 0.0, off));
        assert!(!far_shed_next(true, None, true, 100.0, 100.0, 0.0));
        // On: the minimum hold, then room (our use under the exit line) for the calm period.
        assert!(far_shed_next(true, Some((5000.0, 6804.0)), true, FAR_SHED_MIN_ON_S - 1.0, 100.0, 0.0), "minimum hold");
        assert!(far_shed_next(true, Some((5000.0, 6804.0)), true, 100.0, FAR_SHED_EXIT_CALM_S - 1.0, 0.0), "room not yet for long enough");
        assert!(far_shed_next(true, Some((6000.0, 6804.0)), true, 100.0, 0.0, 0.0), "no room yet");
        assert!(!far_shed_next(true, Some((5000.0, 6804.0)), true, FAR_SHED_MIN_ON_S, FAR_SHED_EXIT_CALM_S, 0.0));
    }

    /// RC28b (owner session 2026-10-13): the shed's exit is our use under the live budget by a
    /// card-sized margin, so an 8 GB card with other processes on it can reach it; after it ends
    /// the near-paging rule waits the minimum off time (a hard overrun does not).
    #[test]
    fn far_shed_exit_is_reachable_on_8gb_and_does_not_flap() {
        // 8017 MiB card: 4 % = 321 MiB (was 1280 under the driver's budget).
        assert_eq!(far_shed_exit_margin(8017.0).round(), 321.0);
        // Small cards never go under two pool steps.
        assert_eq!(far_shed_exit_margin(4096.0), FAR_SHED_EXIT_MIN_MIB);
        // Owner session 17:04: live budget 5761, our use 5147 MiB → 614 under: an exit line that
        // the old rule (driver 5569 ≤ 6823 − 1280 = 5543) just missed.
        let (used, budget) = (5147.0, 5761.0);
        assert!(used <= budget - far_shed_exit_margin(8017.0));
        // Just off: near paging with the levers spent may not re-enter until the minimum off time.
        assert!(!far_shed_next(false, Some((6400.0, 6804.0)), true, 0.0, 0.0, FAR_SHED_MIN_OFF_S - 1.0));
        assert!(far_shed_next(false, Some((6400.0, 6804.0)), true, 0.0, 0.0, FAR_SHED_MIN_OFF_S));
        // A hard overrun re-enters at once.
        assert!(far_shed_next(false, Some((6900.0, 6804.0)), false, 0.0, 0.0, 0.0));
    }

    /// RC28b: the pool regrows only after the far geometry it was traded against is back.
    #[test]
    fn pool_growth_waits_for_far_geometry() {
        // Shed on: up to HL's floor only (a below-floor paging cut recovers to it, no further).
        assert_eq!(lever_ceiling(500.0, true, false, 5000.0, 0.0, 5800.0), POOL_FLOOR_MIB);
        assert_eq!(lever_ceiling(1256.0, true, false, 5000.0, 0.0, 5800.0), 1256.0, "never below the current pool");
        // Far meshes evicted (600 MiB): growth only while use + evicted + a step + the margin fit.
        assert_eq!(lever_ceiling(1000.0, false, true, 5200.0, 600.0, 5800.0), 1000.0, "5200 + 600 + 128 + 256 > 5800: no growth");
        assert_eq!(lever_ceiling(1000.0, false, true, 4500.0, 600.0, 5800.0), f32::INFINITY);
        // No lever engaged: no ceiling.
        assert_eq!(lever_ceiling(1000.0, false, false, 5700.0, 0.0, 5800.0), f32::INFINITY);
    }

    /// RC28b: UE's pool budgets every texture. 1300 MiB outside the streamer on a 3000 MiB cap
    /// leaves the streamed chains 1700; never a cut, never under HL's floor.
    #[test]
    fn pool_counts_textures_outside_it() {
        assert_eq!(texture_total_ceiling(1500.0, 1400.0, 2700.0, 3000.0), 1700.0);
        assert_eq!(texture_total_ceiling(2000.0, 1400.0, 2700.0, 3000.0), 2000.0, "growth only: the current pool stands");
        assert_eq!(texture_total_ceiling(500.0, 400.0, 3000.0, 3000.0), POOL_FLOOR_MIB, "never under HL's floor");
        assert_eq!(texture_total_ceiling(1500.0, 1400.0, 0.0, 3000.0), f32::INFINITY, "no sample yet");
    }

    /// The watchdogs' phrase for the driver's view (TOUR at the stall: 7160 of 6804).
    #[test]
    fn driver_view_text_names_paging() {
        assert_eq!(view_text(Some((7160.0, 6804.0))), "7160/6804 MiB (OVER the OS budget: paging)");
        assert_eq!(view_text(Some((6400.0, 6804.0))), "6400/6804 MiB (near paging)");
        assert_eq!(view_text(Some((5480.0, 6642.0))), "5480/6642 MiB");
        assert_eq!(view_text(None), "n/a");
    }

    /// render-128 COLDD: a cut that frees no allocator memory is not repeated.
    #[test]
    fn ineffective_pool_cuts_are_not_repeated() {
        // The first cut, 1884 → 1520 MiB (364), lowered reserved use 5572 → 5503 only: stalled.
        assert!(!cut_effective(5572.0, 5503.0, 364.0));
        // A cut that gave back a quarter or more of itself keeps the lever; no cut is trivially fine.
        assert!(cut_effective(5572.0, 5480.0, 364.0));
        assert!(cut_effective(5572.0, 5572.0, 0.0));
        // Use that rose after a cut (COLDD's swap storm) is the clearest stall.
        assert!(!cut_effective(5602.0, 5987.0, 500.0));
    }

    #[test]
    fn driver_budget_only_lowers_ours() {
        // No driver report (DX12 / Metal / no extension): our own 85 %.
        assert_eq!(live_budget(8192.0, Some(5000.0), None), 8192.0 * BUDGET_FRACTION);
        assert_eq!(live_budget(8192.0, None, Some((5000.0, 7000.0))), 8192.0 * BUDGET_FRACTION);
        // Others hold 1.5 GB: driver usage 5000 of a 6500 budget → our cap 5000 + (6500-640-5000).
        assert_eq!(live_budget(8192.0, Some(5000.0), Some((5000.0, 6500.0))), 5860.0);
        // A roomy driver budget never raises ours above 85 %.
        assert_eq!(live_budget(8192.0, Some(1000.0), Some((1000.0, 8000.0))), 8192.0 * BUDGET_FRACTION);
    }

    /// render-13: the vendored index-table lookup that `free` uses. Stock Bevy's inverted
    /// comparator never found the base table of a two-table (`ExtendedMaterial`) slab, so the
    /// base's textures were never released (the GPU texture leak behind every OOM since render-9).
    #[test]
    fn bindless_index_table_lookup_finds_every_table() {
        use bevy::pbr::openhl_find_index_table as find;
        // StandardMaterial alone: one table.
        assert_eq!(find([0..31], 5), Some(0));
        assert_eq!(find([0..31], 31), None);
        // ExtendedMaterial<StandardMaterial, LayersExt>: base 0..31 + extension 50..89.
        let two = [0..31, 50..89];
        assert_eq!(find(two.clone(), 0), Some(0));
        assert_eq!(find(two.clone(), 5), Some(0), "base index in a two-table slab (stock Bevy: None)");
        assert_eq!(find(two.clone(), 30), Some(0));
        assert_eq!(find(two.clone(), 40), None);
        assert_eq!(find(two.clone(), 50), Some(1));
        assert_eq!(find(two.clone(), 88), Some(1));
        assert_eq!(find(two, 89), None);
        let three = [0..31, 50..51, 60..90];
        for (i, want) in [(3, Some(0)), (50, Some(1)), (55, None), (70, Some(2)), (95, None)] {
            assert_eq!(find(three.clone(), i), want, "index {i}");
        }
    }

    /// Startup-conflict rule: the render-world audit systems initialise and run in a bare World.
    #[test]
    fn audit_systems_run_in_a_world() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(LeakAudit::default());
        world.insert_resource(GpuImageStats::default());
        world.run_system_once(leak_audit).expect("leak_audit params valid");
        world.run_system_once(gpu_image_stats).expect("gpu_image_stats params valid");
        world.run_system_once(view_census).expect("view_census params valid");
    }

    /// Owner play-test client3 numbers: 8 GB card, cap 3000, own budget 6814.
    #[test]
    fn pool_regrows_from_driver_only_pressure() {
        let (cap, own) = (3000.0, 8017.0 * BUDGET_FRACTION);
        // Driver-only overrun (used 4.8 GB of a 3.7 GB live budget): never below the soft floor,
        // and a pool sitting at HL's 1000 MiB floor climbs back to it.
        assert_eq!(next_pool(1000.0, 937.0, 4795.0, 3715.0, own, cap), 1128.0);
        assert_eq!(next_pool(1500.0, 1400.0, 4795.0, 3715.0, own, cap), 1500.0);
        // A cut waits until the previous one has drained.
        assert_eq!(next_pool(2417.0, 2900.0, 4640.0, 4529.0, own, cap), 2417.0);
        assert_eq!(next_pool(2417.0, 2400.0, 4640.0, 4529.0, own, cap), 2161.0);
        // Over our own budget (real OOM risk): down to HL's floor.
        assert_eq!(next_pool(1500.0, 1500.0, 7400.0, 6800.0, own, cap), POOL_FLOOR_MIB);
        // Room again: grows at 256 MiB of margin, up to the cap.
        assert_eq!(next_pool(1500.0, 1500.0, 4000.0, 4300.0, own, cap), 1628.0);
        assert_eq!(next_pool(1500.0, 1500.0, 4100.0, 4300.0, own, cap), 1500.0);
        assert_eq!(next_pool(2950.0, 2900.0, 3000.0, 6000.0, own, cap), cap);
        // RC26 (render-134 X1B): an idle pool (886 MiB committed) stops growing at committed + half
        // the room (886 + 894 = 1780), not at the 3000 MiB cap; it is never shrunk by this rule.
        assert_eq!(next_pool(1700.0, 886.0, 4455.0, 6243.0, own, cap), 1780.0);
        assert_eq!(next_pool(1780.0, 886.0, 4455.0, 6243.0, own, cap), 1780.0);
        assert_eq!(next_pool(2780.0, 886.0, 4455.0, 6243.0, own, cap), 2780.0);
        // ... and up to the soft floor whatever the slack.
        assert_eq!(next_pool(1000.0, 100.0, 4455.0, 4900.0, own, cap), 1128.0);
        // A small card: the soft floor is HL's floor.
        assert_eq!(next_pool(1000.0, 1000.0, 3500.0, 3000.0, 3400.0 * 2.0, 1000.0), 1000.0);
        assert!(near_paging((6327.0, 6516.0)) && near_paging((6353.0, 6721.0)) && !near_paging((5880.0, 6708.0)));
        // render-47's regrowth (driver 5466–5490 / 6396–6453 ≈ 86 %) still grows; 90 % holds.
        assert!(may_grow((5490.0, 6396.0)) && may_grow((5530.0, 6453.0)) && !may_grow((5691.0, 6312.0)) && may_grow((0.0, 0.0)));
        // Near paging, `own` drops to the budget: the pool cuts below the soft floor.
        assert_eq!(next_pool(1500.0, 1400.0, 5100.0, 4900.0, 4900.0, cap), POOL_FLOOR_MIB.max(1400.0 - 200.0 - POOL_STEP_MIB));
    }

    /// RC5 L4: growth waits for 60 s of calm and 10 s since the last grow, one step at a time;
    /// cuts are never held.
    #[test]
    fn pool_ramp_grows_slowly_after_calm() {
        assert_eq!(soft_floor(3000.0), 1500.0);
        assert_eq!(soft_floor(1000.0), 1000.0);
        assert_eq!(ramp_gate(1628.0, 1500.0, 30.0, 60.0), 1500.0);
        assert_eq!(ramp_gate(1628.0, 1500.0, 61.0, 5.0), 1500.0);
        assert_eq!(ramp_gate(1628.0, 1500.0, 61.0, 11.0), 1628.0);
        assert_eq!(ramp_gate(3000.0, 1500.0, 61.0, 11.0), 1628.0);
        assert_eq!(ramp_gate(1200.0, 1500.0, 0.0, 0.0), 1200.0);
        assert_eq!(ramp_gate(1500.0, 1500.0, 0.0, 0.0), 1500.0);
        // RC6: below HL's floor, back to the floor in one step after a short calm.
        assert_eq!(ramp_gate(1950.0, 568.0, 5.0, 60.0), 568.0);
        assert_eq!(ramp_gate(1950.0, 568.0, 16.0, 0.0), POOL_FLOOR_MIB);
        assert_eq!(ramp_gate(800.0, 568.0, 16.0, 0.0), 800.0);
    }

    #[test]
    fn pool_follows_the_card() {
        assert_eq!(pool_cap(8192.0, 3000.0), 3000.0);
        assert_eq!(pool_cap(6144.0, 3000.0), 2304.0);
        assert_eq!(pool_cap(2048.0, 3000.0), POOL_FLOOR_MIB);
        assert_eq!(pool_cap(24576.0, 5000.0), 5000.0);
    }

    /// Render lead v13 slab classes (vendored bevy_pbr `openhl_slab_class`): opaque materials
    /// whose shadows skip the material stay apart from masked / wind casters and from
    /// transparent ones, so cascades and the transparent pass bind only their own slabs.
    #[test]
    fn slab_classes_allocator_selftest() {
        // render-70 regression: mixed-class materials land in slabs of their class, a re-prepare
        // with a changed class keeps its binding (sticky, no move), no slot is shared.
        bevy::pbr::openhl_slab_class_selftest().unwrap();
    }

    #[test]
    fn slab_classes_split_by_pass_use() {
        use bevy::pbr::openhl_slab_class as class;
        use bevy::prelude::AlphaMode;
        if std::env::var("OPENHL_SLAB_CLASSES").is_ok_and(|v| v == "0") {
            return;
        }
        assert_eq!(class(AlphaMode::Opaque, false), 0);
        assert_eq!(class(AlphaMode::Opaque, true), 1);
        assert_eq!(class(AlphaMode::Mask(0.5), false), 1);
        assert_eq!(class(AlphaMode::AlphaToCoverage, false), 1);
        for m in [AlphaMode::Blend, AlphaMode::Premultiplied, AlphaMode::Add, AlphaMode::Multiply] {
            assert_eq!(class(m, false), 2);
        }
    }
}

#[cfg(test)]
mod paging_cut_tests {
    use super::*;

    #[test]
    fn cuts_below_the_floor_only_at_the_floor_over_budget_and_drained() {
        // render-96 H2d: pool 1000 at its floor, used 5109 over budget 4329, committed 937.
        assert_eq!(paging_cut(1000.0, 937.0, 5109.0, 4329.0, 500.0), Some(500.0));
        // Under the budget, or not drained, or above the floor: nothing.
        assert_eq!(paging_cut(1000.0, 937.0, 4000.0, 4329.0, 500.0), None);
        assert_eq!(paging_cut(1000.0, 1200.0, 5109.0, 4329.0, 500.0), None);
        assert_eq!(paging_cut(1500.0, 1400.0, 5109.0, 4329.0, 500.0), None);
        // A small overshoot cuts a little, never under the floor; a floor of 1000 turns it off.
        assert_eq!(paging_cut(1000.0, 937.0, 4400.0, 4329.0, 500.0), Some(1000.0_f32.min(937.0) - 71.0 - POOL_STEP_MIB));
        assert_eq!(paging_cut(1000.0, 937.0, 5109.0, 4329.0, 1000.0), None);
    }
}

// ---------------------------------------------------------------------------------------------
// RC35 red-patch diagnostics (`OPENHL_INPLACE_DIAG=1`, off by default; logs only).
// Forest HISM meshes (moss mounds `MI_OL_RiverBank_A_A`, `MI_OL_Rock_Md`, the pine trunk
// `MI_OL_PineHeroTree_A`) draw flat red for ~40 s after a teleport on a warm cache, and not with
// `OPENHL_MATERIAL_INPLACE=0`. The main world names the materials drawn under those glTF slots
// (`OPENHL_INPLACE_DIAG_MATS`, comma-separated, overrides the three); the vendored bevy_pbr logs
// their re-prepare decisions, and the render world probes their slot and mesh instances.

fn inplace_diag() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_INPLACE_DIAG").is_ok_and(|v| v == "1"))
}

/// Watched material ids and their slot name (read by the render-world probe).
static INPLACE_NAMES: std::sync::Mutex<Vec<(bevy::asset::UntypedAssetId, String)>> = std::sync::Mutex::new(Vec::new());

type InplaceItem<'a> = (
    &'a bevy::gltf::GltfMaterialName,
    Option<&'a MeshMaterial3d<StandardMaterial>>,
    Option<&'a MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>>,
    Option<&'a MeshMaterial3d<crate::hlmaterial::surfaces::SurfaceMaterial>>,
);

/// Every 2 s: the material ids drawn under the watched slot names.
fn inplace_watch(q: Query<InplaceItem>, time: Res<Time<Real>>, mut last: Local<f32>) {
    let now = time.elapsed_secs();
    if now - *last < 2.0 {
        return;
    }
    *last = now;
    let names: Vec<String> = std::env::var("OPENHL_INPLACE_DIAG_MATS")
        .map(|v| v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_else(|_| ["MI_OL_RiverBank_A_A", "MI_OL_Rock_Md", "MI_OL_PineHeroTree_A"].map(str::to_owned).to_vec());
    let mut found: Vec<(bevy::asset::UntypedAssetId, String)> = vec![];
    for (n, std, layers, surf) in &q {
        if !names.iter().any(|w| w == &n.0) {
            continue;
        }
        let ids = [std.map(|m| m.0.id().untyped()), layers.map(|m| m.0.id().untyped()), surf.map(|m| m.0.id().untyped())];
        for id in ids.into_iter().flatten() {
            if !found.iter().any(|(f, _)| *f == id) {
                found.push((id, n.0.clone()));
            }
        }
    }
    if let Ok(mut w) = bevy::pbr::OPENHL_WATCH.lock() {
        *w = found.iter().map(|(id, _)| *id).collect();
    }
    bevy::pbr::OPENHL_WATCH_ON.store(!found.is_empty(), Ordering::Relaxed);
    if let Ok(mut n) = INPLACE_NAMES.lock() {
        if *n != found {
            info!("inplace-diag: watching {} material(s): {:?}", found.len(), found);
        }
        *n = found;
    }
}

/// Render world, every frame counted; every 15 frames per watched material: its binding, the
/// slab probe (vendored `openhl_probe`) and how many of its mesh instances carry another binding.
/// A line is logged when it differs from the material's previous one (and every 300 frames).
fn inplace_probe(world: &World, mut frame: Local<u64>, mut prev: Local<std::collections::HashMap<bevy::asset::UntypedAssetId, String>>) {
    if !inplace_diag() {
        return;
    }
    *frame += 1;
    bevy::pbr::OPENHL_DIAG_FRAME.store(*frame, Ordering::Relaxed);
    if *frame % 15 != 0 {
        return;
    }
    // rc37fix: every 120 frames, every bound bindless material's slot (signature vs binding arrays,
    // data hashes) and every mesh instance's cached binding vs its material's, whatever is watched.
    if *frame % 120 == 0
        && let (Some(allocators), Some(bindings), Some(instances), Some(meshes)) = (
            world.get_resource::<bevy::pbr::MaterialBindGroupAllocators>(),
            world.get_resource::<bevy::pbr::RenderMaterialBindings>(),
            world.get_resource::<bevy::pbr::RenderMaterialInstances>(),
            world.get_resource::<bevy::pbr::RenderMeshInstances>(),
        )
    {
        let (checked, bad, lines) = allocators.openhl_audit_all_slots(bindings, 6);
        let (mut users, mut stale) = (0usize, 0usize);
        let mut example = None;
        for (e, m) in instances.instances.iter() {
            let (Some(b), Some(q)) = (bindings.get(&m.asset_id).copied(), meshes.render_mesh_queue_data(*e)) else { continue };
            users += 1;
            let mb = q.shared.material_bindings_index();
            if mb != b {
                stale += 1;
                example.get_or_insert((m.asset_id, b.group.0, b.slot.0, mb.group.0, mb.slot.0));
            }
        }
        if bad > 0 || stale > 0 || *frame % 1200 == 0 {
            info!("inplace-audit f{}: {checked} materials, {bad} with a BAD slot; {users} mesh instances, {stale} with another binding{}", *frame, example.map_or(String::new(), |x| format!(" (e.g. {:?} is slab {} slot {}, instance has slab {} slot {})", x.0, x.1, x.2, x.3, x.4)));
            for l in lines {
                info!("inplace-audit f{}: {l}", *frame);
            }
        }
    }
    let names = INPLACE_NAMES.lock().map(|n| n.clone()).unwrap_or_default();
    if names.is_empty() {
        return;
    }
    let (Some(allocators), Some(bindings), Some(instances), Some(meshes)) = (
        world.get_resource::<bevy::pbr::MaterialBindGroupAllocators>(),
        world.get_resource::<bevy::pbr::RenderMaterialBindings>(),
        world.get_resource::<bevy::pbr::RenderMaterialInstances>(),
        world.get_resource::<bevy::pbr::RenderMeshInstances>(),
    ) else {
        return;
    };
    let mut users: std::collections::HashMap<bevy::asset::UntypedAssetId, Vec<bevy::render::sync_world::MainEntity>> = std::collections::HashMap::new();
    for (e, m) in instances.instances.iter() {
        if names.iter().any(|(id, _)| *id == m.asset_id) {
            users.entry(m.asset_id).or_default().push(*e);
        }
    }
    for (id, name) in &names {
        let Some(b) = bindings.get(id).copied() else { continue };
        let slot = allocators.openhl_probe(id.type_id(), b).unwrap_or_else(|| "non-bindless".to_owned());
        let es = users.get(id).map_or(&[][..], |v| &v[..]);
        let mut stale = 0usize;
        let mut example = None;
        for e in es {
            if let Some(q) = meshes.render_mesh_queue_data(*e) {
                let mb = q.shared.material_bindings_index();
                if mb != b {
                    stale += 1;
                    example.get_or_insert((mb.group.0, mb.slot.0));
                }
            }
        }
        let line = format!(
            "{name} ({}): slab {} slot {} | {slot} | instances {} with another binding {stale}{}",
            if id.type_id() == std::any::TypeId::of::<crate::hlmaterial::layers::LayersMaterial>() { "layers" } else { "other" },
            b.group.0,
            b.slot.0,
            es.len(),
            example.map_or(String::new(), |(g, s)| format!(" (e.g. slab {g} slot {s})"))
        );
        if prev.get(id) != Some(&line) || *frame % 300 == 0 {
            info!("inplace-diag f{}: {line}", *frame);
            prev.insert(*id, line);
        }
    }
}


#[cfg(test)]
mod inplace_diag_tests {
    use super::*;

    /// New systems (RC35 diagnostics) initialise in a bare World.
    #[test]
    fn inplace_systems_initialise() {
        let mut world = World::new();
        IntoSystem::into_system(inplace_watch).initialize(&mut world);
        IntoSystem::into_system(inplace_probe).initialize(&mut world);
    }
}
