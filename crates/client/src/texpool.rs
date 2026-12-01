//! Texture install-read pool (cache v14): a small set of dedicated std threads, below-normal
//! priority, that run texstream's loads which read top mips from the HL install (Oodle reads of
//! 5-10 ms each). It is NOT the Bevy IO or AsyncCompute pool: glb loads (transit is IO-bound) and
//! compute work never wait behind a texture read, and a slow read never parks a Bevy thread.
//!
//! - `OPENHL_TEX_THREADS` (default 3, 1..=16) worker threads.
//! - **Demand-ordered.** Each job carries a priority (texstream's demand, screen px per UV unit:
//!   close-up and near-camera textures are the largest). A free worker takes the highest-priority
//!   queued job; texstream re-keys queued jobs every frame ([`PoolTask::set_priority`]) as the
//!   camera moves.
//! - **Bounded.** At most `threads × 2` jobs queued + running ([`has_room`]); texstream only
//!   submits while there is room, highest demand first, so the queue never holds stale work.
//! - **Cancel on drop.** Dropping a [`PoolTask`] before a worker took it skips the job.

use std::{
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::Instant,
};

type Work = Box<dyn FnOnce() + Send + 'static>;

struct Job {
    prio: Arc<AtomicU32>,
    cancelled: Arc<AtomicBool>,
    seq: u64,
    work: Work,
}

struct Shared {
    queue: Mutex<(Vec<Job>, u64)>,
    wake: Condvar,
    /// Queued + running.
    load: AtomicUsize,
    threads: usize,
    /// Finished jobs, total run time (µs), worst run time (µs), total queue wait (µs).
    stats: [std::sync::atomic::AtomicU64; 4],
}

static POOL: OnceLock<Arc<Shared>> = OnceLock::new();

fn threads_from_env(v: Option<&str>, default: usize) -> usize {
    v.and_then(|s| s.trim().parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(default).min(16)
}

/// Default thread count: the shipped 3, or with the hardware-scaling knobs on (`OPENHL_HW_KNOBS=1`)
/// the plan for this machine and tier (2 under 6 CPUs, 3 up to 16; hardware-scaling.md §1).
fn default_threads() -> usize {
    if !crate::hw::knobs_enabled() {
        return 3;
    }
    let tier = crate::hw::forced_tier().or_else(|| std::env::var("OPENHL_QUALITY").ok().and_then(|v| crate::render::Quality::parse(&v))).unwrap_or_default();
    crate::hw::threads::plan(crate::hw::threads::logical_cpus(), tier).tex
}

fn pool() -> &'static Arc<Shared> {
    POOL.get_or_init(|| {
        let threads = threads_from_env(std::env::var("OPENHL_TEX_THREADS").ok().as_deref(), default_threads());
        let s = Arc::new(Shared { queue: Mutex::new((vec![], 0)), wake: Condvar::new(), load: AtomicUsize::new(0), threads, stats: Default::default() });
        for i in 0..threads {
            let s = s.clone();
            let _ = std::thread::Builder::new().name(format!("texpool-{i}")).spawn(move || worker(s));
        }
        bevy::log::info!("texpool: {threads} install-read threads (below-normal priority, demand-ordered)");
        s
    })
}

fn lower_thread_priority() {
    #[cfg(windows)]
    // SAFETY: plain Win32 call on the current thread's pseudo-handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux, PRIO_PROCESS with who = 0 sets the calling thread's nice value.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 5);
    }
}

/// Index of the job a worker should take: highest priority, oldest first among equals.
fn pick(q: &[Job]) -> Option<usize> {
    q.iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| f32::from_bits(a.prio.load(Ordering::Relaxed)).total_cmp(&f32::from_bits(b.prio.load(Ordering::Relaxed))).then(b.seq.cmp(&a.seq)))
        .map(|(i, _)| i)
}

fn worker(s: Arc<Shared>) {
    lower_thread_priority();
    loop {
        let job = {
            let mut g = s.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // Cancelled jobs leave without running.
                let before = g.0.len();
                g.0.retain(|j| !j.cancelled.load(Ordering::Relaxed));
                s.load.fetch_sub(before - g.0.len(), Ordering::SeqCst);
                if let Some(i) = pick(&g.0) {
                    break g.0.swap_remove(i);
                }
                g = s.wake.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        };
        let t = Instant::now();
        (job.work)();
        let us = t.elapsed().as_micros() as u64;
        s.stats[0].fetch_add(1, Ordering::Relaxed);
        s.stats[1].fetch_add(us, Ordering::Relaxed);
        s.stats[2].fetch_max(us, Ordering::Relaxed);
        s.load.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A submitted job's result.
pub struct PoolTask<T> {
    prio: Arc<AtomicU32>,
    cancelled: Arc<AtomicBool>,
    out: Arc<Mutex<Option<T>>>,
}

impl<T> PoolTask<T> {
    pub fn is_finished(&self) -> bool {
        self.out.lock().map_or(true, |o| o.is_some())
    }
    /// The result once finished (once).
    pub fn take(&self) -> Option<T> {
        self.out.lock().ok().and_then(|mut o| o.take())
    }
    /// Re-key a queued job (no effect once a worker took it).
    pub fn set_priority(&self, p: f32) {
        self.prio.store(p.to_bits(), Ordering::Relaxed);
    }
}

impl<T> Drop for PoolTask<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Whether a new job may be submitted now (queued + running < threads × 2).
pub fn has_room() -> bool {
    let s = pool();
    s.load.load(Ordering::SeqCst) < s.threads * 2
}

/// Queue `f` at `priority` (higher runs first). Callers check [`has_room`] first; a submit past it
/// still queues (never drops work).
pub fn submit<T: Send + 'static>(priority: f32, f: impl FnOnce() -> T + Send + 'static) -> PoolTask<T> {
    let s = pool();
    let prio = Arc::new(AtomicU32::new(priority.to_bits()));
    let cancelled = Arc::new(AtomicBool::new(false));
    let out = Arc::new(Mutex::new(None));
    let o = out.clone();
    let queued = Instant::now();
    let st = s.clone();
    let work: Work = Box::new(move || {
        st.stats[3].fetch_add(queued.elapsed().as_micros() as u64, Ordering::Relaxed);
        let r = f();
        if let Ok(mut g) = o.lock() {
            *g = Some(r);
        }
    });
    s.load.fetch_add(1, Ordering::SeqCst);
    {
        let mut g = s.queue.lock().unwrap_or_else(|e| e.into_inner());
        g.1 += 1;
        let seq = g.1;
        g.0.push(Job { prio: prio.clone(), cancelled: cancelled.clone(), seq, work });
    }
    s.wake.notify_one();
    PoolTask { prio, cancelled, out }
}

/// `texpool: N threads, L in flight | jobs J, avg R ms (max M), wait W ms` (for texstream's line).
pub fn summary() -> String {
    let Some(s) = POOL.get() else { return "texpool: idle".into() };
    let n = s.stats[0].load(Ordering::Relaxed).max(1) as f64;
    format!(
        "texpool: {} threads, {} in flight | jobs {}, avg {:.1} ms (session max {:.1}), queue wait avg {:.1} ms",
        s.threads,
        s.load.load(Ordering::Relaxed),
        s.stats[0].load(Ordering::Relaxed),
        s.stats[1].load(Ordering::Relaxed) as f64 / n / 1000.0,
        s.stats[2].load(Ordering::Relaxed) as f64 / 1000.0,
        s.stats[3].load(Ordering::Relaxed) as f64 / n / 1000.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(p: f32, seq: u64) -> Job {
        Job { prio: Arc::new(AtomicU32::new(p.to_bits())), cancelled: Arc::new(AtomicBool::new(false)), seq, work: Box::new(|| {}) }
    }

    #[test]
    fn highest_demand_first_then_oldest() {
        let q = vec![job(5.0, 1), job(900.0, 2), job(900.0, 3), job(0.5, 4)];
        assert_eq!(pick(&q), Some(1));
        // Re-keying a queued job changes the order.
        q[3].prio.store(1.0e5_f32.to_bits(), Ordering::Relaxed);
        assert_eq!(pick(&q), Some(3));
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn thread_count_from_env() {
        assert_eq!(threads_from_env(None, 3), 3);
        assert_eq!(threads_from_env(Some("0"), 3), 3);
        assert_eq!(threads_from_env(Some("6"), 3), 6);
        assert_eq!(threads_from_env(Some("99"), 3), 16);
        assert!((2..=4).contains(&default_threads()));
    }

    #[test]
    fn jobs_run_and_return_results() {
        let tasks: Vec<_> = (0..8).map(|i| submit(i as f32, move || i * 2)).collect();
        let t = Instant::now();
        while !tasks.iter().all(PoolTask::is_finished) {
            assert!(t.elapsed().as_secs() < 10, "pool stalled");
            std::thread::yield_now();
        }
        let mut got: Vec<i32> = tasks.iter().filter_map(PoolTask::take).collect();
        got.sort();
        assert_eq!(got, (0..8).map(|i| i * 2).collect::<Vec<_>>());
    }
}
