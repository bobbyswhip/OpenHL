//! Worker threads sized to the machine (docs/design/hardware-scaling.md §1).
//!
//! Bevy runs the frame's systems on its compute pool (the main thread joins in) and the render
//! thread beside it; everything a load does (tier parses, glb loads, texture slicing, trimesh
//! builds, pipeline compiles) runs on the IO and async-compute pools, and texture install reads
//! on `crate::texpool`'s threads. On a 4-core machine those loader threads used to compete with
//! the two threads that produce frames at equal priority, so the loading UI stuttered while the
//! world came in. Now:
//!
//! - [`plan`] sizes the pools from the logical CPU count (and the tier): small machines keep
//!   two IO threads and one async thread, big ones the wide IO pool of transit-7.
//! - Every IO and async-compute thread lowers its own scheduling priority as it starts
//!   ([`lower_current_thread_priority`], Bevy's `on_thread_spawn` hook): the OS gives the main
//!   and render threads the cores first, loaders fill what is left. `OPENHL_HW_LOW_PRIO=0` = all
//!   normal (A/B).
//!
//! The priority call is the only OS-specific bit, behind `cfg`s that already exist in this crate
//! (Win32 `SetThreadPriority`, Linux `setpriority`); other platforms are a no-op. Nothing a
//! player installs.

use std::sync::Arc;

use crate::render::Quality;

/// Thread counts for the pools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolPlan {
    pub io: usize,
    pub async_compute: usize,
    pub compute: usize,
    /// `crate::texpool` install-read threads.
    pub tex: usize,
}

/// Logical CPUs, with the `OPENHL_HW_THREADS` test override.
pub fn logical_cpus() -> usize {
    std::env::var("OPENHL_HW_THREADS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or_else(bevy::tasks::available_parallelism)
}

/// Pools for `cpus` logical CPUs at `tier`.
///
/// - IO: half the CPUs between 2 and 14 (transit-7: glb loads are a long jump's critical path),
///   but at most 4 on the two low tiers (those machines also have the least memory bandwidth).
/// - async compute: a quarter, 1..=8 (Bevy's rule), at most 2 on the low tiers.
/// - compute (the frame's systems): what is left of the CPUs after the two quarter pools, ≥ 1
///   (Bevy's rule, unchanged: it runs the frame).
/// - texture reads: 2 under 6 CPUs, 3 up to 16, the tier's number above.
pub fn plan(cpus: usize, tier: Quality) -> PoolPlan {
    let cpus = cpus.max(1);
    let quarter = ((cpus as f32 * 0.25).round() as usize).clamp(1, 8);
    let mut io = ((cpus as f32 * 0.5).round() as usize).clamp(2, 14).max(quarter);
    let mut async_compute = quarter;
    let knobs_tex = super::tiers::TierKnobs::for_quality(tier).tex_threads;
    if tier <= Quality::Low {
        io = io.min(4);
        async_compute = async_compute.min(2);
    }
    let compute = cpus.saturating_sub(quarter * 2).max(1);
    let tex = if cpus < 6 { 2 } else if cpus <= 16 { 3.min(knobs_tex.max(2)) } else { knobs_tex };
    PoolPlan { io, async_compute, compute, tex }
}

/// Lower the calling thread's scheduling priority one step (below normal). Portable: a no-op
/// where the platform has no cheap equivalent.
pub fn lower_current_thread_priority() {
    #[cfg(windows)]
    // SAFETY: plain Win32 call on the current thread's pseudo-handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: PRIO_PROCESS with who = 0 sets the calling thread's nice value on Linux.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 5);
    }
}

/// Loader threads below normal priority: **opt-in** (`OPENHL_HW_LOW_PRIO=1`). Measured off
/// (hardware-scaling.md §5.4): on a 4-CPU box it starved the loaders the frame waits on (a
/// priority inversion: a 180 s load with one 52 s frame against 79 s at normal priority), and on
/// 28 threads it changed nothing. Kept as a switch for re-testing, never the default.
pub fn low_priority_loaders() -> bool {
    std::env::var("OPENHL_HW_LOW_PRIO").is_ok_and(|v| v == "1")
}

/// The tier the pool plan uses: the real one with the knobs on, else High (= the shipped sizes).
pub fn plan_tier(tier: crate::render::Quality) -> crate::render::Quality {
    if super::knobs_enabled() { tier } else { crate::render::Quality::High }
}

static PLAN_NOTE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `play::task_pools` runs before Bevy's logger exists: it leaves its summary line here and
/// [`take_plan_note`] logs it from the hardware-scaling plugin's build.
pub fn note_plan(line: String) {
    let _ = PLAN_NOTE.set(line);
}

pub fn take_plan_note() -> Option<&'static str> {
    PLAN_NOTE.get().map(String::as_str)
}

/// The `on_thread_spawn` hook for a loader pool (None when the A/B switch is off).
pub fn loader_spawn_hook() -> Option<Arc<dyn Fn() + Send + Sync + 'static>> {
    low_priority_loaders().then(|| Arc::new(lower_current_thread_priority) as Arc<dyn Fn() + Send + Sync + 'static>)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_machines_keep_a_frame_thread_free() {
        let p = plan(4, Quality::Low);
        assert_eq!(p, PoolPlan { io: 2, async_compute: 1, compute: 2, tex: 2 });
        let p = plan(4, Quality::VeryLow);
        assert_eq!(p.io + p.async_compute + p.tex, 5);
        let p = plan(6, Quality::Medium);
        assert_eq!((p.io, p.async_compute, p.compute, p.tex), (3, 2, 2, 3));
    }

    #[test]
    fn big_machines_keep_the_wide_io_pool() {
        assert_eq!(plan(28, Quality::High), PoolPlan { io: 14, async_compute: 7, compute: 14, tex: 3 });
        assert_eq!(plan(16, Quality::High), PoolPlan { io: 8, async_compute: 4, compute: 8, tex: 3 });
        assert_eq!(plan(64, Quality::Ultra), PoolPlan { io: 14, async_compute: 8, compute: 48, tex: 4 });
        // A low tier on a big machine still caps its loader pools (memory bandwidth).
        assert_eq!(plan(16, Quality::Low), PoolPlan { io: 4, async_compute: 2, compute: 8, tex: 2 });
    }

    #[test]
    fn hook_is_a_callable_that_does_not_panic() {
        if let Some(h) = loader_spawn_hook() {
            std::thread::spawn(move || h()).join().unwrap();
        }
    }
}
