//! Rust-heap holder trace (RC48 RAM investigation, render-161: Rust heap ~8 GB live, of which
//! mesh and image data are ~1.5 GB).
//!
//! `OPENHL_HEAP_TRACE=<KiB>` (dev, off by default): allocations of at least that size are recorded
//! exactly, smaller ones by sampling (one allocation per `OPENHL_HEAP_TRACE_SAMPLE_KIB`, default
//! 256, allocated bytes, weighted by that interval), each with its call stack
//! (`RtlCaptureStackBackTrace`, no allocation) in a sharded table outside the Rust heap. Every
//! `OPENHL_HEAP_TRACE_EVERY_S` (default 60) a background thread groups the live records by their
//! first three non-allocator frames (dbghelp symbols from the shipped `openhl.pdb`) and logs the
//! top holders as `heap trace:` lines. Off: one relaxed load per (de)allocation.
//!
//! `OPENHL_HEAP_CHURN=1` (with `OPENHL_HEAP_TRACE`, perffight 2026-10-20: the client allocates
//! 1-3 GB/s at steady state) also keeps every recorded allocation's stack in a ring, and each
//! report names the top *allocators* by bytes allocated per second since the last report
//! (`heap churn:` lines), whether or not the blocks are still live.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::Relaxed};

const SHARDS: usize = 64;
const PER_SHARD: usize = 8192;
const FRAMES: usize = 16;

#[derive(Clone, Copy)]
struct Entry {
    ptr: usize,
    weight: usize,
    frames: [usize; FRAMES],
}

/// 0 = free slot, 1 = tombstone.
const TOMB: usize = 1;

static ON: AtomicBool = AtomicBool::new(false);
static TABLE: AtomicPtr<Entry> = AtomicPtr::new(std::ptr::null_mut());
static LOCKS: [AtomicBool; SHARDS] = [const { AtomicBool::new(false) }; SHARDS];
/// Allocations at least this big are traced exactly.
static BIG: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Sampling interval (bytes) below [`BIG`].
static SAMPLE: AtomicUsize = AtomicUsize::new(256 * 1024);
static DROPPED: AtomicUsize = AtomicUsize::new(0);
/// `OPENHL_HEAP_CHURN=1`: ring of recorded allocations (weight + stack), reset by each report.
static CHURN: AtomicPtr<Entry> = AtomicPtr::new(std::ptr::null_mut());
static CHURN_NEXT: AtomicUsize = AtomicUsize::new(0);
const CHURN_CAP: usize = 1 << 18;

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static COUNTDOWN: Cell<isize> = const { Cell::new(0) };
}

#[inline]
pub fn on() -> bool {
    ON.load(Relaxed)
}

fn hash(ptr: usize) -> usize {
    (ptr >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn with_shard<R>(ptr: usize, f: impl FnOnce(&mut [Entry], usize) -> R) -> R {
    let h = hash(ptr);
    let shard = h >> 58; // top 6 bits
    let lock = &LOCKS[shard];
    while lock.compare_exchange_weak(false, true, std::sync::atomic::Ordering::Acquire, Relaxed).is_err() {
        std::hint::spin_loop();
    }
    // SAFETY: the table holds SHARDS * PER_SHARD entries (allocated in `init` before ON); this
    // shard's slice is only touched under its lock.
    let slice = unsafe { std::slice::from_raw_parts_mut(TABLE.load(Relaxed).add(shard * PER_SHARD), PER_SHARD) };
    let r = f(slice, h & (PER_SHARD - 1));
    lock.store(false, std::sync::atomic::Ordering::Release);
    r
}

/// Called by the global allocator after an allocation succeeded (only while [`on`]).
pub fn alloc(ptr: *mut u8, size: usize) {
    if ptr.is_null() {
        return;
    }
    let weight = if size >= BIG.load(Relaxed) {
        size
    } else {
        let interval = SAMPLE.load(Relaxed) as isize;
        let hit = COUNTDOWN.with(|c| {
            let v = c.get() - size as isize;
            if v <= 0 {
                c.set(v + interval);
                true
            } else {
                c.set(v);
                false
            }
        });
        if !hit {
            return;
        }
        interval as usize
    };
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    let mut frames = [0usize; FRAMES];
    #[cfg(windows)]
    // SAFETY: writes at most FRAMES pointers into a local array; no allocation.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, FRAMES as u32, frames.as_mut_ptr() as *mut *mut core::ffi::c_void, std::ptr::null_mut());
    }
    let ring = CHURN.load(Relaxed);
    if !ring.is_null() {
        let i = CHURN_NEXT.fetch_add(1, Relaxed);
        if i < CHURN_CAP {
            // SAFETY: the ring holds CHURN_CAP entries; slot i is claimed by the fetch_add above
            // (a report racing with this write can read a torn entry: diagnostic only).
            unsafe { ring.add(i).write(Entry { ptr: ptr as usize, weight, frames }) };
        }
    }
    let placed = with_shard(ptr as usize, |s, mut i| {
        for _ in 0..64 {
            if s[i].ptr <= TOMB {
                s[i] = Entry { ptr: ptr as usize, weight, frames };
                return true;
            }
            i = (i + 1) & (PER_SHARD - 1);
        }
        false
    });
    if !placed {
        DROPPED.fetch_add(1, Relaxed);
    }
    BUSY.with(|b| b.set(false));
}

/// Called by the global allocator before a block is freed (only while [`on`]).
pub fn free(ptr: *mut u8) {
    with_shard(ptr as usize, |s, mut i| {
        for _ in 0..64 {
            if s[i].ptr == ptr as usize {
                s[i].ptr = TOMB;
                return;
            }
            if s[i].ptr == 0 {
                return;
            }
            i = (i + 1) & (PER_SHARD - 1);
        }
    });
}

/// Reads `OPENHL_HEAP_TRACE` and starts the report thread.
pub fn init() {
    let Some(kib) = std::env::var("OPENHL_HEAP_TRACE").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|k| *k > 0) else { return };
    let every = std::env::var("OPENHL_HEAP_TRACE_EVERY_S").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(60).max(10);
    if let Some(s) = std::env::var("OPENHL_HEAP_TRACE_SAMPLE_KIB").ok().and_then(|v| v.parse::<usize>().ok()).filter(|s| *s > 0) {
        SAMPLE.store(s * 1024, Relaxed);
    }
    let layout = std::alloc::Layout::array::<Entry>(SHARDS * PER_SHARD).expect("trace table layout");
    // SAFETY: the system allocator (not the counted global one), zeroed = every slot free.
    let t = unsafe { std::alloc::GlobalAlloc::alloc_zeroed(&std::alloc::System, layout) } as *mut Entry;
    if t.is_null() {
        return;
    }
    TABLE.store(t, Relaxed);
    if std::env::var("OPENHL_HEAP_CHURN").is_ok_and(|v| v == "1") {
        let layout = std::alloc::Layout::array::<Entry>(CHURN_CAP).expect("churn ring layout");
        // SAFETY: the system allocator, as for the table above.
        CHURN.store(unsafe { std::alloc::GlobalAlloc::alloc_zeroed(&std::alloc::System, layout) } as *mut Entry, Relaxed);
    }
    BIG.store(kib * 1024, Relaxed);
    ON.store(true, Relaxed);
    let _ = std::thread::Builder::new().name("heap-trace".into()).spawn(move || {
        BUSY.with(|b| b.set(true));
        let mut last = std::time::Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(every));
            report(kib);
            report_churn(last.elapsed().as_secs_f64());
            last = std::time::Instant::now();
        }
    });
}

#[cfg(windows)]
pub(crate) fn symbol(ip: usize, cache: &mut std::collections::HashMap<usize, String>) -> String {
    use windows_sys::Win32::System::Diagnostics::Debug::{SymFromAddr, SymInitialize, SymSetOptions, SYMBOL_INFO};
    static INIT: std::sync::Once = std::sync::Once::new();
    let proc: windows_sys::Win32::Foundation::HANDLE = -1isize as _;
    INIT.call_once(|| {
        // SAFETY: plain dbghelp calls on the current-process pseudo handle.
        unsafe {
            SymSetOptions(0x2 | 0x4); // SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS
            SymInitialize(proc, std::ptr::null(), 1);
        }
    });
    if let Some(s) = cache.get(&ip) {
        return s.clone();
    }
    #[repr(C)]
    struct Buf {
        info: SYMBOL_INFO,
        name: [u8; 1024],
    }
    // SAFETY: zeroed POD, SizeOfStruct = sizeof(SYMBOL_INFO) as dbghelp requires.
    let mut b: Buf = unsafe { std::mem::zeroed() };
    b.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
    b.info.MaxNameLen = 1000;
    let mut disp = 0u64;
    // SAFETY: the buffer outlives the call and has MaxNameLen bytes after the header.
    let ok = unsafe { SymFromAddr(proc, ip as u64, &mut disp, &mut b.info) } != 0;
    let s = if ok {
        let p = b.info.Name.as_ptr() as *const u8;
        let n = (b.info.NameLen as usize).min(1000);
        // SAFETY: dbghelp wrote NameLen bytes at Name.
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n) }).into_owned()
    } else {
        format!("0x{ip:x}")
    };
    cache.insert(ip, s.clone());
    s
}

#[cfg(not(windows))]
pub(crate) fn symbol(ip: usize, _: &mut std::collections::HashMap<usize, String>) -> String {
    format!("0x{ip:x}")
}

/// Frames that only say "an allocation happened".
fn boring(s: &str) -> bool {
    const SKIP: [&str; 21] = [
        "alloc", "core", "std", "hashbrown", "mimalloc", "CountingAlloc", "heaptrace", "__rust", "RtlCapture", "smallvec", "bytemuck", "memcpy", "memmove", "raw_vec", "spec_from", "spec_extend", "clone", "Clone", "to_vec", "to_owned", "collect",
    ];
    // v0-mangled names put the crate first (`…NtCs…_5alloc3vec…`); match crate::path segments.
    SKIP.iter().any(|k| s.contains(&format!("_{}{k}", k.len())) || s.starts_with(k) || s.contains(&format!("{k}::")))
}

/// Groups a stack by its first three non-allocator frames.
fn stack_key(frames: &[usize; FRAMES], cache: &mut std::collections::HashMap<usize, String>) -> String {
    let mut key = vec![];
    for &ip in frames.iter().filter(|ip| **ip != 0) {
        let s = symbol(ip, cache);
        if !boring(&s) {
            key.push(s);
            if key.len() == 3 {
                break;
            }
        }
    }
    if key.is_empty() { "(allocator frames only)".into() } else { key.join(" < ") }
}

/// `OPENHL_HEAP_CHURN=1`: the top allocators (MiB/s) since the last report, then a fresh ring.
fn report_churn(secs: f64) {
    let ring = CHURN.load(Relaxed);
    if ring.is_null() {
        return;
    }
    let n = CHURN_NEXT.load(Relaxed).min(CHURN_CAP);
    let mut cache = std::collections::HashMap::new();
    let mut groups: std::collections::HashMap<String, (usize, usize)> = std::collections::HashMap::new();
    let mut total = 0usize;
    for i in 0..n {
        // SAFETY: i < CHURN_CAP (see `alloc`).
        let e = unsafe { ring.add(i).read() };
        total += e.weight;
        let g = groups.entry(stack_key(&e.frames, &mut cache)).or_default();
        g.0 += 1;
        g.1 += e.weight;
    }
    let full = CHURN_NEXT.swap(0, Relaxed) > CHURN_CAP;
    let mut v: Vec<_> = groups.into_iter().collect();
    v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let s = secs.max(1.0) * 1048576.0;
    bevy::log::info!("heap churn: {n} records over {secs:.0} s, ~{:.0} MiB/s allocated{}", total as f64 / s, if full { " (ring full: the rest of the window unrecorded)" } else { "" });
    for (k, (c, b)) in v.iter().take(40) {
        bevy::log::info!("heap churn: {:>7.1} MiB/s in {c:>6}: {k}", *b as f64 / s);
    }
}

fn report(kib: usize) {
    use std::collections::HashMap;
    // Copy the live entries out shard by shard (no lock is held while allocating).
    let mut live: Vec<Entry> = Vec::with_capacity(1 << 18);
    for shard in 0..SHARDS {
        let lock = &LOCKS[shard];
        while lock.compare_exchange_weak(false, true, std::sync::atomic::Ordering::Acquire, Relaxed).is_err() {
            std::hint::spin_loop();
        }
        // SAFETY: under the shard lock.
        let slice = unsafe { std::slice::from_raw_parts(TABLE.load(Relaxed).add(shard * PER_SHARD), PER_SHARD) };
        for e in slice {
            if e.ptr > TOMB && live.len() < live.capacity() {
                live.push(*e);
            }
        }
        lock.store(false, std::sync::atomic::Ordering::Release);
    }
    let mut cache = HashMap::new();
    let mut groups: HashMap<String, (usize, usize)> = HashMap::new();
    let total: usize = live.iter().map(|e| e.weight).sum();
    for e in &live {
        let g = groups.entry(stack_key(&e.frames, &mut cache)).or_default();
        g.0 += 1;
        g.1 += e.weight;
    }
    let mut v: Vec<_> = groups.into_iter().collect();
    v.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    let heap = crate::HEAP_LIVE.load(Relaxed).max(0) as f64 / 1048576.0;
    bevy::log::info!(
        "heap trace: {} live records (>= {kib} KiB exact, smaller sampled every {} KiB) ~{:.0} MiB of {heap:.0} MiB live heap ({} not recorded: shard full)",
        live.len(),
        SAMPLE.load(Relaxed) / 1024,
        total as f64 / 1048576.0,
        DROPPED.load(Relaxed)
    );
    for (k, (n, b)) in v.iter().take(40) {
        bevy::log::info!("heap trace: {:>6.0} MiB in {n:>6}: {k}", *b as f64 / 1048576.0);
    }
}
